use std::collections::HashMap;
use std::path::Path;

use anyhow::{Result, bail};

use super::reconcile::{self, CohortCheck};
use super::seat_resolver::ResolvedSeat;
use super::{Interaction, LayoutLaunch, LeaderRun, Notice};
use crate::agents::AgentState;
use crate::harness::ancestry::LaunchFocus;
use crate::harness::plan::CohortCell;
use crate::harness::resume::{SeatHolder, team_seat_holders};
use crate::harness::spec::{AgentCell, Cell, Column, LayoutSpec};
use crate::ids::{AgentKind, AgentSessionId, Lane, LoginName, PaneId};

pub(super) const SEATS_ALREADY_STARTED: &str =
    "another launch just started these seats; run the launch again";
pub(super) const MEMBER_ENDED_WHILE_STARTING: &str =
    "a cohort member ended while this launch was starting; run the launch again";

#[derive(Clone, Debug)]
pub enum FillRosterSlot {
    Fresh(usize),
    Held {
        handle: String,
        name: Option<String>,
        kind: AgentKind,
        login: Option<LoginName>,
        model: Option<String>,
        tier: Option<crate::agents::TierStamp>,
    },
}

pub struct FillPromptDispatch {
    pub leader_handle: String,
    pub prompt: String,
    pub result: crate::message::dispatch::DispatchResult,
}

pub struct OpenedFill {
    pub started_label: String,
    pub full_leader_index: Option<usize>,
    pub roster_slots: Vec<FillRosterSlot>,
    pub live_prompt: Option<FillPromptDispatch>,
}

#[derive(Clone, Debug)]
pub(super) struct PlannedFill {
    pub(super) team: String,
    pub(super) worktree_name: String,
    pub(super) missing_indices: Vec<usize>,
    pub(super) full_cells: Vec<CohortCell>,
    pub(super) full_leader_index: Option<usize>,
    pub(super) full_prompt_seat_index: Option<usize>,
}

#[derive(Clone)]
pub(super) struct LiveLeaderPrompt {
    pub(super) kind: AgentKind,
    pub(super) launch_key: AgentSessionId,
    pub(super) leader_handle: String,
    pub(super) prompt: String,
    pub(super) focus: bool,
}

#[derive(Clone)]
pub(super) struct FillExecution {
    pub(super) team: String,
    pub(super) worktree_name: String,
    pub(super) started_label: String,
    pub(super) full_leader_index: Option<usize>,
    pub(super) roster_slots: Vec<FillRosterSlot>,
    pub(super) tab_anchor: Option<PaneId>,
    pub(super) live_leader_prompt: Option<LiveLeaderPrompt>,
    pub(super) expected_seats: Vec<(Option<String>, Option<u32>, bool)>,
}

impl FillExecution {
    pub(super) fn attach_kept_live(
        &self,
        err: anyhow::Error,
        has_fresh_prompt: bool,
    ) -> anyhow::Error {
        attach_kept_live(
            err,
            &self.team,
            &self.worktree_name,
            has_fresh_prompt || self.live_leader_prompt.is_some(),
        )
    }
}

pub(super) fn still_starting_error(team: &str, worktree_name: &str, seat_label: &str) -> String {
    format!(
        "{team}#{worktree_name} is still starting its {seat_label}; run the launch again in a moment"
    )
}

pub(super) fn join_call_refusal(team: &str, worktree_name: &str) -> String {
    format!(
        "{team}#{worktree_name} is already running; a launch that joins a live team cannot carry a stay, schema, or timeout"
    )
}

pub(super) fn attach_kept_live(
    err: anyhow::Error,
    team: &str,
    worktree_name: &str,
    has_prompt: bool,
) -> anyhow::Error {
    let note = if has_prompt {
        format!("{team}#{worktree_name} keeps its live seats; no prompt was sent")
    } else {
        format!("{team}#{worktree_name} keeps its live seats")
    };
    let rendered = crate::utils::distinct_error_messages(&err).join(": ");
    err.context(format!("{rendered}\n{note}"))
}

pub(super) fn trim_layout(
    layout: &mut LayoutSpec,
    selected_indices: &[usize],
    seats: &[ResolvedSeat],
) {
    let mut by_slot: HashMap<usize, AgentCell> = selected_indices
        .iter()
        .copied()
        .zip(seats.iter().map(|seat| seat.cell.clone()))
        .collect();
    let mut agent_index = 0usize;
    let mut trimmed_columns = Vec::new();
    for column in std::mem::take(&mut layout.columns) {
        let mut rows = Vec::new();
        for row in column.rows {
            if let Cell::Agent(_) = row {
                let current = agent_index;
                agent_index += 1;
                if let Some(cell) = by_slot.remove(&current) {
                    rows.push(Cell::Agent(cell));
                }
            }
        }
        if !rows.is_empty() {
            trimmed_columns.push(Column {
                rows,
                stacked: column.stacked,
            });
        }
    }
    layout.columns = trimmed_columns;
}

pub(super) fn check_seats(
    agents: &[&AgentState],
    checkout: &Path,
    team: &str,
    expected: &[(Option<String>, Option<u32>, bool)],
    now: jiff::Timestamp,
) -> std::result::Result<(), String> {
    let holders = team_seat_holders(
        agents.iter().copied(),
        checkout,
        team,
        expected
            .iter()
            .map(|(role, ordinal, _)| (role.as_deref(), *ordinal)),
        now,
        &crate::store::runtime::agent_liveness,
    );
    if holders
        .iter()
        .zip(expected)
        .any(|(holder, (_, _, was_held))| !was_held && holder.is_held())
    {
        Err(SEATS_ALREADY_STARTED.to_owned())
    } else if holders
        .iter()
        .zip(expected)
        .any(|(holder, (_, _, was_held))| *was_held && !holder.is_held())
    {
        Err(MEMBER_ENDED_WHILE_STARTING.to_owned())
    } else {
        Ok(())
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "settle re-checks the planned fill against live store state, mux backend, and caller focus"
)]
pub(super) fn settle(
    planned: PlannedFill,
    cohort_target: Option<(String, std::path::PathBuf)>,
    store: &crate::Store,
    backend: &dyn crate::mux::MuxBackend,
    launch: &LayoutLaunch,
    leader_run: Option<&LeaderRun>,
    prompt: Option<&str>,
    focus: LaunchFocus,
    interaction: &mut dyn Interaction,
) -> Result<(Option<Lane>, FillExecution)> {
    let Some((name, path)) = cohort_target else {
        bail!("team fill requires a named worktree");
    };
    let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
    let inputs = reconcile::reconcile_inputs_for_seat(
        launch,
        leader_run,
        planned.full_prompt_seat_index,
        None,
    );
    match reconcile::inspect_cohort_launch(
        &projection.agents,
        &path,
        Some(&planned.team),
        &planned.full_cells,
        &inputs,
        jiff::Timestamp::now(),
    ) {
        CohortCheck::PromptSeatStarting { seat_label } => {
            bail!(
                "{}",
                still_starting_error(&planned.team, &name, &seat_label)
            );
        }
        CohortCheck::Fill {
            lane,
            holders,
            missing_indices,
        } if missing_indices == planned.missing_indices => {
            let notice = reconcile_notice(
                &planned.team,
                &planned.worktree_name,
                &planned.full_cells,
                &planned.missing_indices,
            );
            interaction.notice(Notice::FillReconcile(&notice))?;
            let live_peers: Vec<&AgentState> = projection
                .agents
                .iter()
                .filter(|agent| agent.ended_at.is_none())
                .collect();
            let snapshot = store.snapshot_cached().ok();
            let pane_for = |agent: &AgentState| {
                agent
                    .pane
                    .as_ref()
                    .map(|pane| pane.pane_id.clone())
                    .or_else(|| {
                        snapshot
                            .as_ref()
                            .and_then(|snapshot| crate::address::bind_agent(snapshot, agent))
                            .map(|binding| binding.pane.pane_id.clone())
                    })
                    .filter(|pane_id| pane_id.mux() == backend.name())
            };
            let mut roster_slots = Vec::with_capacity(holders.len());
            let mut expected_seats = Vec::with_capacity(holders.len());
            let mut fresh_cursor = 0usize;
            let mut first_live_pane = None;
            let mut leader_live_pane = None;
            let mut live_leader_prompt = None;
            for (index, holder) in holders.iter().enumerate() {
                expected_seats.push((
                    planned.full_cells[index].role.clone(),
                    u32::try_from(index).ok(),
                    holder.is_held(),
                ));
                match *holder {
                    SeatHolder::Missing => {
                        roster_slots.push(FillRosterSlot::Fresh(fresh_cursor));
                        fresh_cursor += 1;
                    }
                    SeatHolder::Live(agent) | SeatHolder::Starting(agent) => {
                        let handle = held_handle(agent, &live_peers);
                        if let Some(pane_id) = pane_for(agent) {
                            if first_live_pane.is_none() {
                                first_live_pane = Some(pane_id.clone());
                            }
                            if planned.full_leader_index == Some(index) {
                                leader_live_pane = Some(pane_id);
                            }
                        }
                        if planned.full_prompt_seat_index == Some(index)
                            && let Some(prompt) = prompt
                        {
                            live_leader_prompt = Some(LiveLeaderPrompt {
                                kind: agent.kind.clone(),
                                launch_key: agent.launch_key().clone(),
                                leader_handle: handle.clone(),
                                prompt: prompt.to_owned(),
                                focus: focus.takes_focus(),
                            });
                        }
                        roster_slots.push(FillRosterSlot::Held {
                            handle,
                            name: agent.name.clone(),
                            kind: agent.kind.clone(),
                            login: agent.login.clone(),
                            model: agent.model.clone(),
                            tier: agent.tier.as_deref().cloned(),
                        });
                    }
                }
            }
            let execution = FillExecution {
                started_label: started_label(&planned.full_cells, &planned.missing_indices),
                team: planned.team,
                worktree_name: planned.worktree_name,
                full_leader_index: planned.full_leader_index,
                roster_slots,
                tab_anchor: leader_live_pane.or(first_live_pane),
                live_leader_prompt,
                expected_seats,
            };
            Ok((lane, execution))
        }
        CohortCheck::Fill {
            missing_indices, ..
        } => {
            if planned
                .missing_indices
                .iter()
                .any(|index| !missing_indices.contains(index))
            {
                bail!("{SEATS_ALREADY_STARTED}");
            }
            bail!("{MEMBER_ENDED_WHILE_STARTING}");
        }
        CohortCheck::Present { .. } => bail!("{SEATS_ALREADY_STARTED}"),
        CohortCheck::Absent | CohortCheck::Closed { .. } | CohortCheck::ReaddSeat { .. } => {
            bail!("{MEMBER_ENDED_WHILE_STARTING}");
        }
    }
}

pub(super) fn finish_opened(
    fill: FillExecution,
    workspace: &crate::ResolvedWorkspace,
    backend: &dyn crate::mux::MuxBackend,
    store: &crate::Store,
    interaction: &mut dyn Interaction,
) -> Result<OpenedFill> {
    let live_prompt = if let Some(live_leader) = fill.live_leader_prompt {
        let dispatched = (|| -> Result<reconcile::PromptDispatch> {
            let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
            let live_peers: Vec<&AgentState> = projection
                .agents
                .iter()
                .filter(|agent| agent.ended_at.is_none())
                .collect();
            let leader_agent = projection
                .agents
                .iter()
                .filter(|agent| {
                    agent.kind == live_leader.kind
                        && agent.launch_key() == &live_leader.launch_key
                        && agent.ended_at.is_none()
                })
                .max_by_key(|agent| agent.epoch)
                .ok_or_else(|| anyhow::anyhow!("leader is no longer live"))?;
            reconcile::dispatch_cohort_prompt(
                workspace,
                backend,
                store,
                leader_agent,
                &live_peers,
                &live_leader.prompt,
            )
        })()
        .map_err(|err| {
            let cause = crate::utils::distinct_error_messages(&err).join(": ");
            err.context(format!(
                "started {}, but the prompt did not reach @{}: {cause}; run the same launch again to send it",
                fill.started_label, live_leader.leader_handle
            ))
        })?;
        for (handle, reason) in &dispatched.result.wake_warnings {
            let _ = interaction.notice(Notice::Warning(&format!("warning: {handle}: {reason}")));
        }
        if live_leader.focus
            && let Err(error) = reconcile::focus_existing(
                workspace,
                backend,
                store,
                &live_leader.kind,
                &live_leader.launch_key,
                interaction,
            )
        {
            let _ = interaction.notice(Notice::Warning(&format!(
                "warning: could not focus the leader's pane: {error:#}"
            )));
        }
        Some(FillPromptDispatch {
            leader_handle: live_leader.leader_handle,
            prompt: live_leader.prompt,
            result: dispatched.result,
        })
    } else {
        None
    };
    Ok(OpenedFill {
        started_label: fill.started_label,
        full_leader_index: fill.full_leader_index,
        roster_slots: fill.roster_slots,
        live_prompt,
    })
}

fn held_handle(agent: &AgentState, live_peers: &[&AgentState]) -> String {
    let rendered = crate::address::agent_handle(agent, live_peers, false);
    let trimmed = rendered.strip_prefix('@').unwrap_or(&rendered);
    if trimmed == agent.agent_id.as_str() && agent.agent_id.is_provisional() {
        agent
            .role
            .clone()
            .or_else(|| agent.name.clone())
            .unwrap_or_else(|| agent.kind.as_str().to_owned())
    } else {
        trimmed.to_owned()
    }
}

fn join_words(words: &[&str]) -> String {
    match words {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [first, second] => format!("{first} and {second}"),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn missing_roles<'a>(cells: &'a [CohortCell], missing_indices: &[usize]) -> Option<Vec<&'a str>> {
    missing_indices
        .iter()
        .map(|&index| cells.get(index)?.role.as_deref())
        .collect()
}

fn reconcile_notice(
    team: &str,
    worktree_name: &str,
    cells: &[CohortCell],
    missing_indices: &[usize],
) -> String {
    let (seat, fresh) = match missing_indices.len() {
        1 => ("seat", "a fresh one"),
        _ => ("seats", "fresh ones"),
    };
    let missing = match missing_roles(cells, missing_indices) {
        Some(roles) => format!("its {} {seat}", join_words(&roles)),
        None => format!("{} of its {} seats", missing_indices.len(), cells.len()),
    };
    format!("{team}#{worktree_name} is already running without {missing}; starting {fresh}")
}

fn started_label(cells: &[CohortCell], missing_indices: &[usize]) -> String {
    match missing_roles(cells, missing_indices) {
        Some(roles) => join_words(&roles),
        None if missing_indices.len() == 1 => "1 seat".to_owned(),
        None => format!("{} seats", missing_indices.len()),
    }
}
