#[cfg(test)]
use std::collections::{BTreeSet, HashSet};

use jiff::Timestamp;

use crate::agents::AgentState;
use crate::diag::record::DiagEvent;
use crate::ids::AgentKind;
use crate::pane::PaneRef;
use crate::store::snapshot::panes::{
    LazyAgentPairingDiagnostic, PaneBinder, PaneBindingDisposition, PaneBindingIndex, PaneWiring,
    compute_lazy_agent_pairings_with_index,
};
use crate::store::snapshot::process::row_from_process;
use crate::store::snapshot::row::{AgentCard, PaneAgent, RowCard, SidebarRow};

use super::super::SidebarSnapshot;

pub(super) struct RowProjection {
    pub(super) rows: Vec<SidebarRow>,
    /// Every live agent pane bound this fold, uncapped — the resolution source.
    /// Built here at the binding site so it never inherits row capping, ordering,
    /// or the standalone-ask rows that share the agent-card shape.
    pub(super) agent_panes: Vec<PaneAgent>,
    pub(super) diagnostics: Vec<DiagEvent>,
    pub(super) lazy_diagnostics: Vec<LazyAgentPairingDiagnostic>,
}

#[cfg(test)]
pub(crate) fn row_identity_violations<'a>(
    rows: impl IntoIterator<Item = &'a SidebarRow>,
) -> Vec<String> {
    let mut pane_ids = HashSet::new();
    let mut agent_ids = BTreeSet::new();
    let mut violations = Vec::new();
    for row in rows {
        if let Some(pane) = row.pane.as_ref()
            && !pane_ids.insert(pane.pane_id.clone())
        {
            violations.push(format!("duplicate pane row {}", pane.pane_id));
        }
        if row.is_agent() && !agent_ids.insert(row.id.clone()) {
            violations.push(format!("duplicate agent row {}", row.id));
        }
    }
    violations
}

impl SidebarSnapshot {
    pub(super) fn rows_from_admitted_panes<'a>(
        &'a self,
        admitted: &[&PaneRef],
        index: PaneBindingIndex<'a>,
    ) -> RowProjection {
        let now = self.now;
        let mut rows = Vec::new();
        let mut agent_panes = Vec::new();
        let mut nested_agents = Vec::new();
        let mut rendered_agents = Vec::new();
        let mut diagnostics = Vec::new();
        let lazy_pairings = compute_lazy_agent_pairings_with_index(admitted, &index);
        let mut binder = PaneBinder::new(
            index,
            &lazy_pairings,
            PaneWiring {
                kinds: &self.wired_kinds,
                default_models: &self.wired_default_models,
                untracked: &self.untracked_kinds,
                own_lanes: &self.own_lanes,
            },
            self.panes_observed_at_ms.or(self.panes_produced_at_ms),
            now,
        );

        for &pane in admitted {
            match binder.resolve(pane) {
                PaneBindingDisposition::Agent(agent) => {
                    agent_panes.push(push_agent_row(&mut rows, agent, pane, now));
                    if !pane.is_floating {
                        rendered_agents.push(agent);
                    }
                }
                PaneBindingDisposition::NestedAgent(agent) => {
                    nested_agents.push((agent, pane));
                }
                PaneBindingDisposition::Idle(row) => {
                    let row = *row;
                    agent_panes.push(pane_agent_from_sessionless(
                        &row,
                        row.lane.as_ref(),
                        pane,
                        &row.name,
                    ));
                    if !pane.is_floating {
                        rows.push(row);
                    }
                }
                PaneBindingDisposition::NotTracked { kind, row, lane } => {
                    if let Some(kind) = kind {
                        agent_panes.push(pane_agent_from_sessionless(
                            &row,
                            lane.as_ref(),
                            pane,
                            kind.as_str(),
                        ));
                    }
                    if !pane.is_floating {
                        rows.push(*row);
                    }
                }
                PaneBindingDisposition::DuplicatePane => {
                    diagnostics.push(DiagEvent::DuplicatePaneId {
                        pane_id: pane.pane_id.clone(),
                    });
                }
                PaneBindingDisposition::Conflict {
                    kind,
                    agent_id,
                    bound_pane,
                } => {
                    diagnostics.push(DiagEvent::RowConflict {
                        agent_kind: kind,
                        agent_session_id: agent_id,
                        bound_pane,
                        conflicting_pane: pane.pane_id.clone(),
                    });
                }
                PaneBindingDisposition::Quarantined => {
                    diagnostics.push(DiagEvent::NewbornQuarantined {
                        pane_id: pane.pane_id.clone(),
                    });
                }
                PaneBindingDisposition::Process => {
                    if !pane.is_floating {
                        rows.push(row_from_process(pane, now));
                    }
                }
                PaneBindingDisposition::Ignored => {}
            }
        }
        drop(binder);
        for (agent, pane) in nested_agents {
            let parent_rendered = rendered_agents.iter().any(|parent| agent.parent_is(parent));
            if parent_rendered {
                agent_panes.push(pane_agent_from_agent(agent, pane));
            } else {
                // A pane-backed child can outlive its launching parent. Keep the
                // normal nested rendering while that parent has a row, but promote
                // the live child rather than making its pane disappear with it.
                agent_panes.push(push_agent_row(&mut rows, agent, pane, now));
                if !pane.is_floating {
                    rendered_agents.push(agent);
                }
            }
        }

        RowProjection {
            rows,
            agent_panes,
            diagnostics,
            lazy_diagnostics: lazy_pairings.into_diagnostics(),
        }
    }
}

fn pane_agent_from_sessionless(
    row: &SidebarRow,
    lane: Option<&crate::ids::Lane>,
    pane: &PaneRef,
    kind: &str,
) -> PaneAgent {
    // A wired pane carries only its kind, pane, and directory's lane — no
    // session, pet name, or ordinal until a lifecycle hook binds one.
    PaneAgent {
        checkout: row.checkout.clone(),
        root_lane: lane.is_some_and(crate::ids::Lane::is_trunk),
        lane: lane.cloned(),
        kind: AgentKind::new_unchecked(kind),
        kind_ordinal: None,
        name: None,
        name_explicit: false,
        profile: None,
        role: None,
        channel: lane.and_then(crate::ids::Lane::pin_name).map(Into::into),
        agent_id: None,
        pane_id: pane.pane_id.clone(),
        pane_pid: pane.pane_pid,
        worktree_path: row.worktree_path.clone(),
        worktree_branch: row.worktree_branch.clone(),
    }
}

/// Push a bound agent's row and return the [`PaneAgent`] for `agent_panes`. The
/// pane comes from the live frame, not the session's own (often unstamped for a
/// daemon-routed agent) record — so resolution reaches the bound pane.
fn push_agent_row(
    rows: &mut Vec<SidebarRow>,
    agent: &AgentState,
    pane: &PaneRef,
    now: Timestamp,
) -> PaneAgent {
    if !pane.is_floating {
        let mut row = row_from_agent(agent, now);
        if row.worktree_path.is_none() {
            row.worktree_path.clone_from(&pane.cwd);
        }
        row.pane = Some(pane.clone());
        rows.push(row);
    }
    pane_agent_from_agent(agent, pane)
}

fn pane_agent_from_agent(agent: &AgentState, pane: &PaneRef) -> PaneAgent {
    PaneAgent {
        checkout: agent.lane_checkout().map(ToOwned::to_owned),
        root_lane: agent.in_trunk(),
        lane: agent.lane.clone(),
        kind: agent.kind.clone(),
        kind_ordinal: agent.kind_ordinal,
        name: agent.name.clone(),
        name_explicit: agent.name_explicit,
        profile: agent.profile.clone(),
        role: agent.role.clone().filter(|_| !agent.replaced),
        channel: agent.channel.clone(),
        agent_id: Some(agent.agent_id.clone()),
        pane_id: pane.pane_id.clone(),
        pane_pid: pane.pane_pid,
        worktree_path: agent.worktree_path.clone().or_else(|| pane.cwd.clone()),
        worktree_branch: agent.worktree_branch.clone(),
    }
}

pub(in crate::store::snapshot) fn row_from_agent(agent: &AgentState, now: Timestamp) -> SidebarRow {
    // `SidebarRow.status` is the *displayed* status. The seed hides permission
    // review; `project_display_status` projects it once the row knows its
    // subagents and its account's rate-limit budget (stall → `failed`,
    // spent-budget → `paused`); native prompts already live on the rollup.
    // The rollup in `snapshot.agents` always keeps the true status.
    SidebarRow {
        id: agent.agent_id.to_string(),
        name: agent.kind.to_string(),
        pane: agent.pane.clone(),
        worktree_path: agent.worktree_path.clone(),
        checkout: agent.lane_checkout().map(ToOwned::to_owned),
        worktree_branch: agent.worktree_branch.clone(),
        channel: agent.channel.clone(),
        lane: agent.lane.clone(),
        unread: false,
        inactive: false,
        archived: false,
        attention_score: 0,
        attention_at_ms: None,
        last_activity: agent.effective_last_activity(),
        card: RowCard::Agent(std::sync::Arc::new(AgentCard::from_agent(agent, now))),
    }
}
