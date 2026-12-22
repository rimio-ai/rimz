use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::agent_activity::AgentActivity;
#[cfg(test)]
use crate::agents::ProviderCapacity;
use crate::agents::session::{NamedSession, PaneSessionDemand, PaneSessionNeed};
use crate::agents::{
    AgentState, AgentStatus, LocalSessionObservation, LocalSessionProjection, LocalSessionState,
    ParkDemotion, TurnPhase,
};
use crate::diag::record::{DiagEvent, LocalSessionBindRejectReason};
use crate::ids::{AgentKind, AgentSessionId, PaneId};
use crate::pane::PaneRef;
use crate::store::snapshot::panes::{
    LazyAgentPairingDiagnostic, PaneBindingIndex, PaneWiring, pane_admits_card, row_from_frame_pane,
};

use super::aggregate::AttentionWindows;
use super::layout::refresh_overlay_group;
use super::{SidebarRow, SidebarSnapshot};

mod projection;

#[cfg(test)]
pub(crate) use projection::row_identity_violations;

impl SidebarSnapshot {
    /// Build provider-local discovery demands for one kind's admitted workspaces.
    pub(crate) fn pane_session_demands(
        &self,
        panes: &[PaneRef],
        kind: &AgentKind,
        workspaces: &[PathBuf],
    ) -> Vec<PaneSessionDemand> {
        if workspaces.is_empty() {
            return Vec::new();
        }
        let bindings = PaneBindingIndex::new(&self.agents);
        let kinds = BTreeSet::from([kind]);
        let facts: Vec<_> = panes
            .iter()
            .map(|pane| LocalPaneFacts::new(pane, &kinds))
            .collect();
        let mut recorded_by_workspace: HashMap<
            &Path,
            (HashSet<&AgentSessionId>, Vec<NamedSession>),
        > = workspaces
            .iter()
            .map(|workspace| (workspace.as_path(), (HashSet::new(), Vec::new())))
            .collect();
        for agent in self.agents.iter() {
            if agent.kind != *kind || agent.ended_at.is_some() || agent.agent_id.is_provisional() {
                continue;
            }
            let Some(worktree) = agent.worktree_path.as_deref() else {
                continue;
            };
            let workspace = crate::utils::path::normalize_path_lexical(Path::new(worktree));
            let Some((seen, recorded)) = recorded_by_workspace.get_mut(workspace.as_path()) else {
                continue;
            };
            if seen.insert(&agent.agent_id) {
                recorded.push(NamedSession {
                    id: agent.agent_id.clone(),
                    transcript_path: agent.transcript_path.as_ref().map(PathBuf::from),
                });
            }
        }
        workspaces
            .iter()
            .map(|workspace| PaneSessionDemand {
                workspace: workspace.clone(),
                panes: panes
                    .iter()
                    .zip(&facts)
                    .filter(|(_, facts)| {
                        facts.kinds.contains(kind) && facts.workspace.as_ref() == Some(workspace)
                    })
                    .map(|(pane, facts)| facts.session_need(pane, kind, &bindings))
                    .collect(),
                recorded: recorded_by_workspace
                    .remove(workspace.as_path())
                    .map(|(_, recorded)| recorded)
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// Merge provider-owned local sessions only after strict one-to-one binding
    /// to the current pane incarnation. These agents are transient snapshot
    /// rows: the durable rollup and event log remain untouched.
    #[doc(hidden)]
    pub(crate) fn with_local_sessions(
        self,
        panes: &[PaneRef],
        observations: Vec<LocalSessionObservation>,
    ) -> Self {
        self.with_local_sessions_and_diagnostics(panes, observations)
            .0
    }

    /// Diagnostic-carrying form used by the shared enrichment spine: the
    /// room host emits the events; callers with a disabled sink and direct
    /// snapshot callers discard them.
    pub(crate) fn with_local_sessions_and_diagnostics(
        mut self,
        panes: &[PaneRef],
        mut observations: Vec<LocalSessionObservation>,
    ) -> (Self, Vec<DiagEvent>) {
        if observations.is_empty() {
            return (self, Vec::new());
        }
        observations.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then(left.session_id.cmp(&right.session_id))
        });
        let mut used_panes = HashSet::new();
        let mut fresh = Vec::new();
        let mut bindings = Vec::new();
        let mut diagnostics = Vec::new();
        let binding_index = PaneBindingIndex::new(&self.agents);
        let admitted: Vec<&PaneRef> = panes
            .iter()
            .filter(|pane| pane_admits_card(pane, None, &binding_index))
            .collect();
        let kinds: BTreeSet<_> = observations
            .iter()
            .map(|observation| &observation.kind)
            .collect();
        let pane_facts: Vec<_> = admitted
            .iter()
            .map(|pane| LocalPaneFacts::new(pane, &kinds))
            .collect();
        let mut session_panes = LocalSessionPaneIndex::new(&admitted, &pane_facts, &binding_index);
        let live_panes: HashSet<_> = admitted.iter().map(|pane| &pane.pane_id).collect();

        for (observation_index, observation) in observations.iter().enumerate() {
            // A hook-bound session already carries stronger identity than a
            // provider's workspace-latest cache: the durable row stamped this
            // exact live pane with the same `(kind, session id)`. Use that
            // authority before command-line resume discovery, then leave the
            // fresh-cache path below for sessions that registered no hook.
            let key = (
                observation.kind.clone(),
                observation.session_id.clone(),
                observation.workspace.clone(),
            );
            if let Some(pane) =
                take_unused_pane(session_panes.stamped.get_mut(&key), &admitted, &used_panes)
            {
                diagnostics.extend(ghost_session_bind(&binding_index, pane, observation));
                // Exact durable identity consumes both sides before lifecycle
                // freshness is considered, so a stale provider fold cannot
                // later bind this pane to another same-cwd session.
                used_panes.insert(&pane.pane_id);
                bindings.push((observation_index, pane));
                continue;
            }
            if let Some(pane) =
                take_unused_pane(session_panes.resumed.get_mut(&key), &admitted, &used_panes)
            {
                used_panes.insert(&pane.pane_id);
                bindings.push((observation_index, pane));
                continue;
            }
            if let Some(index) = session_panes.co_resident.get(&key) {
                let pane = admitted[*index];
                diagnostics.extend(ghost_session_bind(&binding_index, pane, observation));
                // This durable identity is co-resident but does not own the
                // pane. Keep it out of cwd fallback without consuming the pane
                // from the selected conversation's observation.
                continue;
            }
            // A durably ended or dead-owner-expelled session is not a live
            // binding candidate: the store-blind provider cache
            // re-discovers its rollout forever, and adopting an unclaimed
            // same-worktree pane would graft that dead identity onto
            // whichever agent the pane actually hosts.
            if self
                .fenced_sessions
                .contains(&(observation.kind.clone(), observation.session_id.clone()))
            {
                continue;
            }
            // A runtime-visible row can outlive its absent pane when it has
            // no process owner or belongs to a still-live daemon. Hold that
            // fresh fold rather than rebind it elsewhere. Mux rebirth
            // clears pane stamps, so a reborn session re-enters here
            // unstamped; a degraded frame only delays binding one cycle.
            if let Some(agent) = binding_index
                .root_index(observation.kind.as_str(), observation.session_id.as_str())
                .and_then(|index| binding_index.agent(index))
                && let Some(stamped) = agent.pane.as_ref()
                && !live_panes.contains(&stamped.pane_id)
            {
                continue;
            }
            if let Some(fresh_binding_at) = observation.fresh_binding_at {
                fresh.push((observation_index, observation, fresh_binding_at));
            }
        }
        fresh.sort_by(
            |(left_index, left, left_at), (right_index, right, right_at)| {
                right_at
                    .cmp(left_at)
                    .then(right.created_at.cmp(&left.created_at))
                    .then(right.session_id.cmp(&left.session_id))
                    .then(right_index.cmp(left_index))
            },
        );
        for (observation_index, observation, fresh_binding_at) in fresh {
            let mut viable = Vec::new();
            let mut rejected = Vec::new();
            let mut legacy_viable = Vec::new();
            for pane in admitted
                .iter()
                .copied()
                .enumerate()
                .filter(|(_, pane)| !used_panes.contains(&pane.pane_id))
                .filter(|(_, pane)| pane.resumed_session_id.is_none())
                .filter(|(index, _)| pane_facts[*index].matches(observation))
                .map(|(_, pane)| pane)
            {
                if legacy_fresh_pane_allows_bind(pane, observation, fresh_binding_at) {
                    legacy_viable.push(pane);
                }
                match fresh_pane_allows_bind(&binding_index, pane, observation, fresh_binding_at) {
                    Ok(()) => viable.push(pane),
                    Err(reason) => rejected.push((pane, reason)),
                }
            }
            let Some(pane) = unique_closest_pane(&viable) else {
                // Record only a bind the old fail-open fallback would actually
                // have selected, not every historical rollout rejected while
                // scanning a busy same-cwd room.
                if let Some(legacy_pane) = unique_closest_pane(&legacy_viable)
                    && let Some((_, reason)) = rejected
                        .iter()
                        .find(|(pane, _)| pane.pane_id == legacy_pane.pane_id)
                {
                    diagnostics.push(DiagEvent::LocalSessionBindRejected {
                        agent_kind: observation.kind.clone(),
                        agent_session_id: observation.session_id.clone(),
                        pane_id: legacy_pane.pane_id.clone(),
                        reason: *reason,
                    });
                }
                continue;
            };
            used_panes.insert(&pane.pane_id);
            bindings.push((observation_index, pane));
        }
        drop(binding_index);

        for (observation_index, pane) in bindings {
            merge_bound_local_session(
                Arc::make_mut(&mut self.agents),
                &observations[observation_index],
                pane,
                &self.own_lanes,
            );
        }
        (self, diagnostics)
    }

    /// Fold live multiplexer panes into the sidebar view-model. This reducer is
    /// pure: callers own pane discovery and pass the result in, so snapshot
    /// building stays independent of any backend command.
    pub fn with_live_panes(mut self, panes: Vec<PaneRef>, exclude: Option<&PaneId>) -> Self {
        self.fold_live_panes(&panes, exclude, None, &ParkDemotion::default(), None, &[]);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_live_panes_and_provider_capacities(
        mut self,
        panes: Vec<PaneRef>,
        exclude: Option<&PaneId>,
        provider_capacities: &BTreeMap<crate::ids::LoginKey, ProviderCapacity>,
    ) -> Self {
        let demotion = ParkDemotion::new(provider_capacities, BTreeSet::new(), self.now);
        self.fold_live_panes(&panes, exclude, None, &demotion, None, &[]);
        self
    }

    pub fn card_admitted_live_panes(
        &self,
        panes: Vec<PaneRef>,
        exclude: Option<&PaneId>,
    ) -> Vec<PaneRef> {
        let bindings = PaneBindingIndex::new(&self.agents);
        panes
            .into_iter()
            .filter(|pane| pane_admits_card(pane, exclude, &bindings))
            .collect()
    }

    pub(crate) fn with_live_panes_and_diagnostics(
        mut self,
        panes: &[PaneRef],
        exclude: Option<&PaneId>,
        unread_row_ids: Option<&BTreeSet<String>>,
        demotion: &ParkDemotion,
        workflows: &[super::SidebarWorkflow],
        open_pr_roots: &[String],
    ) -> (Self, Vec<DiagEvent>, Vec<LazyAgentPairingDiagnostic>) {
        let (diagnostics, lazy_diagnostics) = self.fold_live_panes(
            panes,
            exclude,
            unread_row_ids,
            demotion,
            Some(workflows),
            open_pr_roots,
        );
        (self, diagnostics, lazy_diagnostics)
    }

    fn fold_live_panes(
        &mut self,
        panes: &[PaneRef],
        exclude: Option<&PaneId>,
        unread_row_ids: Option<&BTreeSet<String>>,
        demotion: &ParkDemotion,
        workflows: Option<&[super::SidebarWorkflow]>,
        open_pr_roots: &[String],
    ) -> (Vec<DiagEvent>, Vec<LazyAgentPairingDiagnostic>) {
        let bindings = PaneBindingIndex::new(&self.agents);
        let admitted: Vec<&PaneRef> = panes
            .iter()
            .filter(|pane| pane_admits_card(pane, exclude, &bindings))
            .collect();
        let mut projection = self.rows_from_admitted_panes(&admitted, bindings);
        if let Some(unread_row_ids) = unread_row_ids {
            stamp_unread_rows(&mut projection.rows, unread_row_ids);
        }
        self.agent_panes = Arc::new(projection.agent_panes);
        let carried;
        let workflows = match workflows {
            Some(workflows) => workflows,
            None => {
                carried = self
                    .worktree_groups
                    .iter()
                    .flat_map(|group| group.workflows.iter().cloned())
                    .collect::<Vec<_>>();
                &carried
            }
        };
        self.worktree_groups = Arc::new(self.build_worktree_groups(
            projection.rows,
            demotion,
            workflows,
            open_pr_roots,
        ));
        (projection.diagnostics, projection.lazy_diagnostics)
    }

    pub(crate) fn remove_pane_rows(&mut self, pane_id: &PaneId) -> bool {
        let mut changed = false;
        for index in 0..self.worktree_groups.len() {
            let group = &self.worktree_groups[index];
            if !group.rows.iter().any(|row| {
                row.pane
                    .as_ref()
                    .is_some_and(|pane| pane.pane_id == *pane_id)
                    || row.as_agent().is_some_and(|agent| {
                        agent
                            .sub_agents
                            .iter()
                            .any(|child| child.pane.as_ref() == Some(pane_id))
                            || agent
                                .delegated_wait
                                .as_ref()
                                .is_some_and(|wait| wait.pane.as_ref() == Some(pane_id))
                    })
            }) {
                continue;
            }
            let group = &mut Arc::make_mut(&mut self.worktree_groups)[index];
            let before = group.rows.len();
            Arc::make_mut(&mut group.rows).retain(|row| {
                !row.pane
                    .as_ref()
                    .is_some_and(|pane| pane.pane_id == *pane_id)
            });
            changed |= group.rows.len() != before;
            for agent in Arc::make_mut(&mut group.rows)
                .iter_mut()
                .filter(|row| {
                    row.as_agent().is_some_and(|agent| {
                        agent
                            .sub_agents
                            .iter()
                            .any(|child| child.pane.as_ref() == Some(pane_id))
                            || agent
                                .delegated_wait
                                .as_ref()
                                .is_some_and(|wait| wait.pane.as_ref() == Some(pane_id))
                    })
                })
                .filter_map(SidebarRow::as_agent_mut)
            {
                for child in &mut agent.sub_agents {
                    if child.pane.as_ref() == Some(pane_id) {
                        child.pane = None;
                        changed = true;
                    }
                }
                if let Some(wait) = agent.delegated_wait.as_mut()
                    && wait.pane.as_ref() == Some(pane_id)
                {
                    wait.pane = None;
                    changed = true;
                }
            }
            refresh_overlay_group(
                group,
                self.now,
                AttentionWindows::from_config(&self.attention),
            );
        }
        if self
            .worktree_groups
            .iter()
            .any(|group| group.rows.is_empty() && !group.stands_without_rows())
        {
            Arc::make_mut(&mut self.worktree_groups)
                .retain(|group| !group.rows.is_empty() || group.stands_without_rows());
        }
        if self
            .focused_pane
            .as_ref()
            .is_some_and(|focused| focused == pane_id)
        {
            self.focused_pane = None;
            changed = true;
        }
        changed
    }

    /// Apply a fused pane-command change to every row on `pane_id`. A row whose
    /// pane already shows `command` is left as pulled. A command that projects
    /// nothing, or an agent of the kind the row already runs, keeps its tenant:
    /// the row stays whole and only its pane command and process start change.
    /// Any other projection is a new tenant that replaces the row and inherits
    /// only the pane slot (`inherit_pane_slot`). A bare `rimz` waits for the
    /// pulled argv.
    pub(crate) fn overlay_pane_command(&mut self, pane_id: &PaneId, command: &str) {
        if command.split_whitespace().count() == 1
            && crate::proc::command::program_label(command) == "rimz"
        {
            return;
        }
        let stale = |row: &SidebarRow| {
            row.pane.as_ref().is_some_and(|pane| {
                pane.pane_id == *pane_id && pane.command.as_deref() != Some(command)
            })
        };
        let wiring = PaneWiring {
            kinds: &self.wired_kinds,
            default_models: &self.wired_default_models,
            untracked: &self.untracked_kinds,
            own_lanes: &self.own_lanes,
        };
        for index in 0..self.worktree_groups.len() {
            if !self.worktree_groups[index].rows.iter().any(stale) {
                continue;
            }
            let group = &mut Arc::make_mut(&mut self.worktree_groups)[index];
            for row in Arc::make_mut(&mut group.rows) {
                if !stale(row) {
                    continue;
                }
                let Some(pane) = row.pane.as_mut() else {
                    continue;
                };
                pane.command = Some(command.to_owned());
                pane.pane_process_start = None;
                let Some(next) = row_from_frame_pane(pane, &wiring, self.now) else {
                    continue;
                };
                if row.is_agent() && next.is_agent() && row.name == next.name {
                    continue;
                }
                *row = inherit_pane_slot(row, next);
            }
            refresh_overlay_group(
                group,
                self.now,
                AttentionWindows::from_config(&self.attention),
            );
        }
    }

    /// Apply a fused session-focus transition. A single focused pane updates
    /// the register and marks the pane viewed until the next pull.
    pub(crate) fn overlay_focus(&mut self, focused: &[PaneId], unfocused: &[PaneId]) -> bool {
        if focused.is_empty() && unfocused.is_empty() {
            return false;
        }
        let mut changed = false;
        if let [pane] = focused {
            if self.focused_pane.as_ref() != Some(pane) {
                self.focused_pane = Some(pane.clone());
                changed = true;
            }
            if !self.viewed_panes.contains(pane) {
                self.viewed_panes.push(pane.clone());
                changed = true;
            }
        } else if self
            .focused_pane
            .as_ref()
            .is_some_and(|active| unfocused.iter().any(|pane_id| pane_id == active))
        {
            self.focused_pane = None;
            changed = true;
        }
        changed
    }

    /// The root agent, or otherwise a launched child, bound to this live pane.
    /// Uses the same stamped-id + process-start rule as the sidebar's card
    /// projection (`PaneBindingIndex`): a pane reused by the multiplexer for a shell
    /// never inherits the agent that once ran there, and a pane shared by two
    /// sessions resolves to the one the card shows. The CLI's `pane list`
    /// overlay reads through this so its annotations match the rendered room.
    pub fn agent_bound_to_pane(&self, pane: &PaneRef) -> Option<&AgentState> {
        let index = PaneBindingIndex::new(&self.agents);
        index
            .stamped_agent(pane)
            .or_else(|| index.stamped_launched_child(pane))
    }

    /// Fold per-agent activity heartbeats into the rollup. The agent's hook
    /// touches its heartbeat on every progress-proving event, so the freshest
    /// touch is a truer `last_activity` than the turn-grained event log — it
    /// advances per tool call, which is what keeps a busy agent's row animated,
    /// recovers an answered ask, and dates a genuine stall. Latency, not truth:
    /// a missing or older heartbeat leaves the event-log value untouched.
    ///
    /// Apply this before [`Self::with_live_panes`] so age, ranking, the
    /// ask-fold guard, and the stall window all read the accurate value.
    pub fn with_agent_activity(mut self, activity: &[AgentActivity]) -> Self {
        for agent in Arc::make_mut(&mut self.agents) {
            let Some(touch) = activity
                .iter()
                .filter(|a| a.kind == agent.kind && a.agent_id == agent.agent_id)
                .max_by_key(|a| a.at)
            else {
                continue;
            };
            agent.apply_activity(touch);
        }
        self
    }
}

// Remove this compatibility path only after LocalSessionBindRejected diagnostics
// from clocked, unsettled panes show legacy binding is unnecessary. Per-pane
// discovery omits history for evidence-free panes and settled reservations, so
// silence from those panes no longer supplies that evidence.
fn legacy_fresh_pane_allows_bind(
    pane: &PaneRef,
    observation: &LocalSessionObservation,
    fresh_binding_at: jiff::Timestamp,
) -> bool {
    match pane.pane_process_start {
        Some(start) => start <= fresh_binding_at && observation.last_activity >= start,
        None => observation.first_event_at.is_some(),
    }
}

fn fresh_pane_allows_bind(
    binding_index: &PaneBindingIndex<'_>,
    pane: &PaneRef,
    observation: &LocalSessionObservation,
    fresh_binding_at: jiff::Timestamp,
) -> Result<(), LocalSessionBindRejectReason> {
    let launch = LocalPaneLaunch::new(binding_index, pane, &observation.kind);
    let launch_owner = launch.owner;
    // The owner's stamp already matched this pane incarnation, and a fork's
    // rollout can predate its own registration hook.
    if launch_owner.is_some_and(|owner| owner.agent_id == observation.session_id) {
        return Ok(());
    }
    if launch_owner
        .is_some_and(|owner| owner.kind == observation.kind && !owner.agent_id.is_provisional())
    {
        return Err(LocalSessionBindRejectReason::PaneReserved);
    }

    // The strongest known lower bound wins. A durable launch can postdate a
    // shell-root process start, while a provider-process start can postdate an
    // older retained launch stamp.
    let clock = launch
        .clock_inputs()
        .max()
        .ok_or(LocalSessionBindRejectReason::NoEvidence)?;
    if clock > fresh_binding_at || observation.last_activity < clock {
        return Err(LocalSessionBindRejectReason::StaleLaunchClock);
    }
    Ok(())
}

fn ghost_session_bind(
    binding_index: &PaneBindingIndex<'_>,
    pane: &PaneRef,
    observation: &LocalSessionObservation,
) -> Option<DiagEvent> {
    let launch = binding_index.latest_launch_agent(pane, &observation.kind)?;
    let launched_at = launch.registered_at?;
    (launch.agent_id != observation.session_id
        && (observation.created_at < launched_at || observation.last_activity < launched_at))
        .then(|| DiagEvent::GhostSessionBind {
            agent_kind: observation.kind.clone(),
            agent_session_id: observation.session_id.clone(),
            pane_id: pane.pane_id.clone(),
        })
}

struct LocalPaneLaunch<'a> {
    owner: Option<&'a AgentState>,
    process_start: Option<jiff::Timestamp>,
}

impl<'a> LocalPaneLaunch<'a> {
    fn new(bindings: &PaneBindingIndex<'a>, pane: &PaneRef, kind: &AgentKind) -> Self {
        Self {
            owner: bindings.latest_launch_agent(pane, kind),
            process_start: pane.pane_process_start,
        }
    }

    fn clock_inputs(&self) -> impl Iterator<Item = jiff::Timestamp> {
        self.process_start
            .into_iter()
            .chain(self.owner.and_then(|owner| owner.registered_at))
    }
}

struct LocalPaneFacts {
    kinds: BTreeSet<AgentKind>,
    workspace: Option<PathBuf>,
}

type SessionPaneKey = (AgentKind, AgentSessionId, PathBuf);

#[derive(Default)]
struct LocalSessionPaneIndex {
    stamped: HashMap<SessionPaneKey, VecDeque<usize>>,
    resumed: HashMap<SessionPaneKey, VecDeque<usize>>,
    co_resident: HashMap<SessionPaneKey, usize>,
}

impl LocalSessionPaneIndex {
    fn new(panes: &[&PaneRef], facts: &[LocalPaneFacts], bindings: &PaneBindingIndex<'_>) -> Self {
        let mut index = Self::default();
        for (pane_index, (&pane, facts)) in panes.iter().zip(facts).enumerate() {
            let Some(workspace) = &facts.workspace else {
                continue;
            };
            let key = |kind: &AgentKind, session: &AgentSessionId| {
                (kind.clone(), session.clone(), workspace.clone())
            };
            if let Some(owner) = facts.stamped_owner(pane, bindings) {
                index
                    .stamped
                    .entry(key(&owner.kind, &owner.agent_id))
                    .or_default()
                    .push_back(pane_index);
            }
            if let Some(session) = &pane.resumed_session_id {
                for kind in &facts.kinds {
                    index
                        .resumed
                        .entry(key(kind, session))
                        .or_default()
                        .push_back(pane_index);
                }
            }
            for agent in facts.stamped_roots(pane, bindings) {
                index
                    .co_resident
                    .entry(key(&agent.kind, &agent.agent_id))
                    .or_insert(pane_index);
            }
        }
        index
    }
}

fn take_unused_pane<'a>(
    candidates: Option<&mut VecDeque<usize>>,
    panes: &[&'a PaneRef],
    used: &HashSet<&PaneId>,
) -> Option<&'a PaneRef> {
    let candidates = candidates?;
    while let Some(index) = candidates.pop_front() {
        let pane = panes[index];
        if !used.contains(&pane.pane_id) {
            return Some(pane);
        }
    }
    None
}

impl LocalPaneFacts {
    fn new(pane: &PaneRef, kinds: &BTreeSet<&AgentKind>) -> Self {
        Self {
            kinds: kinds
                .iter()
                .filter(|kind| pane_may_host_kind(pane, kind.as_str()))
                .map(|kind| (*kind).clone())
                .collect(),
            workspace: crate::store::snapshot::process::pane_worktree_path(pane)
                .map(|workspace| crate::utils::path::normalize_path_lexical(Path::new(workspace))),
        }
    }

    fn stamped_owner<'a>(
        &self,
        pane: &PaneRef,
        bindings: &PaneBindingIndex<'a>,
    ) -> Option<&'a AgentState> {
        bindings
            .stamped_agent(pane)
            .filter(|owner| self.kinds.contains(&owner.kind))
    }

    fn stamped_roots<'a, 'b>(
        &'b self,
        pane: &'b PaneRef,
        bindings: &'b PaneBindingIndex<'a>,
    ) -> impl Iterator<Item = &'a AgentState> + 'b {
        bindings
            .stamped_agents(pane)
            .filter(move |agent| self.kinds.contains(&agent.kind))
    }

    fn session_need(
        &self,
        pane: &PaneRef,
        kind: &AgentKind,
        bindings: &PaneBindingIndex<'_>,
    ) -> PaneSessionNeed {
        let launch = LocalPaneLaunch::new(bindings, pane, kind);
        let named_session = |agent: &AgentState| NamedSession {
            id: agent.agent_id.clone(),
            transcript_path: agent.transcript_path.as_ref().map(PathBuf::from),
        };
        let mut own = self
            .stamped_owner(pane, bindings)
            .filter(|agent| !agent.agent_id.is_provisional())
            .map(named_session)
            .into_iter()
            .collect::<Vec<_>>();
        if let Some(owner) = launch
            .owner
            .filter(|agent| !agent.agent_id.is_provisional())
            && !own.iter().any(|session| session.id == owner.agent_id)
        {
            own.push(named_session(owner));
        }
        let mut named = self
            .stamped_roots(pane, bindings)
            .filter(|agent| !agent.agent_id.is_provisional())
            .filter(|agent| !own.iter().any(|session| session.id == agent.agent_id))
            .map(named_session)
            .collect::<Vec<_>>();
        if let Some(id) = pane
            .resumed_session_id
            .as_ref()
            .filter(|id| !id.is_provisional())
            && !own.iter().chain(&named).any(|session| session.id == *id)
        {
            let transcript_path = bindings
                .root_index(kind.as_str(), id.as_str())
                .and_then(|index| bindings.agent(index))
                .and_then(|agent| agent.transcript_path.as_ref())
                .map(PathBuf::from);
            named.push(NamedSession {
                id: id.clone(),
                transcript_path,
            });
        }
        PaneSessionNeed {
            own,
            named,
            fresh_since: if pane.resumed_session_id.is_none() {
                launch.clock_inputs().next()
            } else {
                None
            },
        }
    }

    fn matches(&self, observation: &LocalSessionObservation) -> bool {
        self.kinds.contains(&observation.kind)
            && self.workspace.as_ref() == Some(&observation.workspace)
    }
}

/// Provider-local observations cannot create a card without stronger binding
/// evidence. Once that evidence names the kind, accept its native ambiguous
/// executable for liveness while generic pane presence continues to abstain.
fn pane_may_host_kind(pane: &PaneRef, kind: &str) -> bool {
    pane.spawn_command
        .as_deref()
        .is_some_and(|command| crate::agents::registry::command_may_be_agent_kind(command, kind))
        || pane.command.as_deref().is_some_and(|command| {
            crate::agents::registry::command_may_be_agent_kind(command, kind)
        })
        || pane
            .hosted_agent_kind
            .as_ref()
            .is_some_and(|hosted| hosted.as_str() == kind)
}

/// Flush-lag cushion before a local session-log fold overrides a hook-backed
/// row for a kind that owns native lifecycle hooks (5x DeepSeek's 200 ms live
/// flush timer).
const NATIVE_HOOK_FALLBACK_LAG: jiff::SignedDuration = jiff::SignedDuration::from_secs(1);

/// Whether a kind owns native hook signals for turns and blocking asks, so a
/// hook-backed durable row stays authoritative inside its local-log flush-lag
/// window before yielding to a strictly fresher log fold.
fn kind_owns_native_lifecycle(kind: &str) -> bool {
    crate::agents::spec_by_kind(kind).is_some_and(|spec| {
        let signals = spec.capabilities.native_signals;
        signals.turn_started && signals.turn_ended && signals.awaiting_input
    })
}

fn local_observation_is_current(agent: &AgentState, observation: &LocalSessionObservation) -> bool {
    if !matches!(observation.projection, LocalSessionProjection::Lifecycle(_)) {
        return false;
    }
    if agent
        .open_ask
        .as_ref()
        .is_some_and(|ask| observation.last_activity <= ask.since)
    {
        return false;
    }
    if kind_owns_native_lifecycle(observation.kind.as_str()) {
        observation.last_activity > agent.last_activity + NATIVE_HOOK_FALLBACK_LAG
    } else {
        observation.last_activity.as_second() >= agent.last_activity.as_second()
    }
}

fn unique_closest_pane<'a>(viable: &[&'a PaneRef]) -> Option<&'a PaneRef> {
    if let [pane] = viable {
        return Some(*pane);
    }
    let newest_start = viable
        .iter()
        .filter_map(|pane| pane.pane_process_start)
        .max()?;
    let mut newest = viable
        .iter()
        .copied()
        .filter(|pane| pane.pane_process_start == Some(newest_start));
    let selected = newest.next()?;
    newest.next().is_none().then_some(selected)
}

fn merge_bound_local_session(
    agents: &mut Vec<AgentState>,
    observation: &LocalSessionObservation,
    pane: &PaneRef,
    own_lanes: &BTreeMap<String, crate::ids::Lane>,
) {
    let exact_index = agents.iter().position(|agent| {
        agent.kind == observation.kind && agent.agent_id == observation.session_id
    });
    let prior_index = exact_index.or_else(|| {
        agents.iter().position(|agent| {
            agent.kind == observation.kind
                && agent.agent_id.is_provisional()
                && agent
                    .pane
                    .as_ref()
                    .is_some_and(|stamped| stamped.pane_id == pane.pane_id)
        })
    });
    let prior = prior_index.map(|index| agents.remove(index));
    agents.retain(|agent| {
        !(agent.kind == observation.kind && agent.agent_id == observation.session_id)
    });
    let mut state = prior.unwrap_or_else(|| empty_local_agent(observation, own_lanes));
    state.agent_id = observation.session_id.clone();
    state.kind = observation.kind.clone();
    state.pane = Some(pane.clone());
    state.worktree_path = Some(observation.workspace.to_string_lossy().into_owned());
    state.transcript_path = Some(observation.transcript_path.to_string_lossy().into_owned());

    if exact_index.is_some() {
        if local_observation_is_current(&state, observation)
            && let LocalSessionProjection::Lifecycle(projection) = &observation.projection
        {
            apply_local_lifecycle(&mut state, observation, projection, true);
        }
    } else {
        state.ping_turn = false;
        state.pinged_at = None;
        state.ping_opened_at = None;
        state.prior_turn = None;
        match &observation.projection {
            LocalSessionProjection::IdentityOnly => {
                state.status = AgentStatus::Idle;
                state.phase = TurnPhase::Idle;
                state.task = None;
                state.prompt = None;
                state.prompt_wake_only = false;
                clear_local_percentage_reading(&mut state);
                state.turn_started_at = None;
                state.user_turn_started_at = None;
                state.keepalive_since = None;
                state.waiting_since = None;
                state.open_ask = None;
                state.compacting_since = None;
                state.last_seen = observation.last_activity;
                state.last_activity = observation.last_activity;
            }
            LocalSessionProjection::Lifecycle(projection) => {
                state.turn_started_at = observation.first_event_at;
                state.user_turn_started_at = observation.first_event_at;
                state.keepalive_since = None;
                apply_local_lifecycle(&mut state, observation, projection, false);
            }
        }
        state.registered_at = Some(observation.created_at);
    }
    agents.push(state);
}

fn apply_local_lifecycle(
    state: &mut AgentState,
    observation: &LocalSessionObservation,
    projection: &LocalSessionState,
    preserve_subsecond_floor: bool,
) {
    // Whole-second provider transcripts admitted by `local_observation_is_current` in the same
    // second as a millisecond-precision hook must not regress `last_activity` or `waiting_since`
    // below the hook's instant, or joining that hook's activity heartbeat falsely answers the ask.
    let effective_activity = if preserve_subsecond_floor {
        observation.last_activity.max(state.last_activity)
    } else {
        observation.last_activity
    };
    state.status = projection.status;
    state.phase = projection.phase;
    state.task = projection.native_prompt_detail.clone();
    if let Some(prompt) = projection.latest_prompt.as_deref() {
        state.observe_prompt(prompt, crate::store::message::prompt_is_wake_only(prompt));
    }
    if let Some(usage) = &projection.usage {
        if !state
            .usage_reading_at
            .is_some_and(|at| effective_activity < at)
        {
            let updates_reading = usage.reading().is_some() || usage.is_reading_cleared();
            state.usage = usage.merge(Some(&state.usage), None);
            if updates_reading {
                state.usage_reading_at = Some(effective_activity);
            }
        }
    } else {
        clear_local_percentage_reading(state);
    }
    state.waiting_since = projection
        .waiting_since
        .map(|since| since.max(effective_activity));
    // Provider-native approvals are observable but remain pane-only.
    state.open_ask = None;
    state.compacting_since = None;
    state.last_seen = if preserve_subsecond_floor {
        state.last_seen.max(effective_activity)
    } else {
        effective_activity
    };
    state.last_activity = effective_activity;
}

fn clear_local_percentage_reading(state: &mut AgentState) {
    if state
        .usage
        .reading()
        .is_some_and(|reading| reading.occupancy_percent().is_some())
    {
        state.usage.clear_reading();
        state.usage_reading_at = None;
    }
}

/// A new row for a session seen only through provider files, in the
/// producer's own lane for its workspace.
fn empty_local_agent(
    observation: &LocalSessionObservation,
    own_lanes: &BTreeMap<String, crate::ids::Lane>,
) -> AgentState {
    let status = match &observation.projection {
        LocalSessionProjection::IdentityOnly => AgentStatus::Idle,
        LocalSessionProjection::Lifecycle(projection) => projection.status,
    };
    let mut state = AgentState::seed(
        observation.kind.clone(),
        observation.session_id.clone(),
        status,
        observation.last_activity,
    );
    state.registered_at = Some(observation.created_at);
    state.login.clone_from(&observation.login);
    state.lane = own_lanes
        .get(observation.workspace.to_string_lossy().as_ref())
        .cloned();
    state.project_lane();
    state
}

fn stamp_unread_rows(
    rows: &mut [crate::store::snapshot::row::SidebarRow],
    unread_row_ids: &BTreeSet<String>,
) {
    for row in rows {
        row.unread = unread_row_ids.contains(&row.id);
    }
}

/// Start `next` as the new tenant of `prior`'s pane. It inherits the pane slot
/// and nothing else: the attention stamp, `prior`'s worktree when `next` has
/// none, the sinks when `next` is a process row (a new agent starts awake), and
/// the unread mark when `next` is an agent row under the same id. Everything
/// else on the row belongs to the tenant.
fn inherit_pane_slot(prior: &SidebarRow, mut next: SidebarRow) -> SidebarRow {
    next.attention_at_ms = prior.attention_at_ms;
    if next.worktree_path.is_none() {
        next.worktree_path.clone_from(&prior.worktree_path);
    }
    if next.is_process() {
        next.inactive = prior.inactive;
        next.archived = prior.archived;
    }
    if next.is_agent() && next.id == prior.id {
        next.unread = prior.unread;
    }
    next
}

#[cfg(test)]
mod tests {
    use super::kind_owns_native_lifecycle;

    #[test]
    fn kind_owns_native_lifecycle_pins_every_builtin_and_unknown_kind() {
        let builtins: Vec<_> = crate::agents::all_definitions().collect();
        assert_eq!(builtins.len(), 18);

        let mut non_native: Vec<_> = builtins
            .into_iter()
            .map(|definition| definition.spec().kind)
            .filter(|kind| !kind_owns_native_lifecycle(kind))
            .collect();
        non_native.sort_unstable();
        assert_eq!(non_native, ["antigravity", "hermes", "kiro"]);
        assert!(!kind_owns_native_lifecycle("unregistered-plugin"));

        let no_ask_manifest = r#"protocol = 1
kind = "noaskbot"
display-name = "No Ask Bot"
process-names = ["noaskbot"]
emits = ["session_start", "turn_start", "turn_end"]
setup-doc = "README.md"
"#;
        let no_start_manifest = r#"protocol = 1
kind = "nostartbot"
display-name = "No Start Bot"
process-names = ["nostartbot"]
emits = ["session_start", "turn_end", "awaiting_input"]
setup-doc = "README.md"
"#;
        let no_end_manifest = r#"protocol = 1
kind = "noendbot"
display-name = "No End Bot"
process-names = ["noendbot"]
emits = ["session_start", "turn_start", "awaiting_input"]
setup-doc = "README.md"
"#;
        let _plugins = crate::agents::registry::overlay_test_plugins(&[
            (
                "testbot",
                crate::agents::registry::TEST_FULL_PLUGIN_MANIFEST,
            ),
            (
                "minimalbot",
                crate::agents::registry::TEST_MINIMAL_PLUGIN_MANIFEST,
            ),
            ("noaskbot", no_ask_manifest),
            ("nostartbot", no_start_manifest),
            ("noendbot", no_end_manifest),
        ]);
        let plugin_actual: Vec<_> = [
            "minimalbot",
            "noaskbot",
            "noendbot",
            "nostartbot",
            "testbot",
        ]
        .into_iter()
        .map(|kind| (kind, kind_owns_native_lifecycle(kind)))
        .collect();
        assert_eq!(
            plugin_actual,
            [
                ("minimalbot", false),
                ("noaskbot", false),
                ("noendbot", false),
                ("nostartbot", false),
                ("testbot", true),
            ]
        );
    }
}
