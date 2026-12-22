use std::collections::BTreeMap;

use jiff::Timestamp;
use tracing::debug;

use crate::agents::context::reading::{ContextFill, JoinedContextReading};
use crate::agents::{
    AgentSessionUsage, AgentState, AgentStatus, DelegatedWait, DelegatedWaitStart, ParkDemotion,
    TurnSettleOutcome,
};
use crate::ids::{Lane, PaneId};
use crate::store::snapshot::row::{SidebarRow, SidebarSubAgent, SubAgentTokens};

use super::super::layout::cmp_start_asc;
use crate::store::session_death::GHOST_SESSION_TTL_SECS;

use super::{AgentKey, AgentProjectionIndex};

pub(super) struct DelegatedChildren {
    pub(super) parks: BTreeMap<AgentKey, (AgentStatus, String)>,
    pub(super) waits: BTreeMap<AgentKey, DelegatedWait>,
}

/// Nest each subagent under its parent root row. A subagent is a reduced
/// `AgentState` carrying `parent_agent_id`; native children are paneless, while
/// launched children retain their pane binding and nest when their parent renders.
pub(super) fn attach_sub_agents_indexed(
    rows: &mut [SidebarRow],
    index: &AgentProjectionIndex<'_>,
    live_pane: impl Fn(&AgentState) -> Option<PaneId>,
    now: Timestamp,
    demotion: &ParkDemotion,
    stalled_after_secs: u32,
    no_request_after_secs: u32,
) -> DelegatedChildren {
    let mut delegated_parks = BTreeMap::new();
    let mut delegated_waits = BTreeMap::new();
    let row_by_parent = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.as_agent().is_some())
        .map(|(row_index, row)| {
            (
                (
                    crate::ids::AgentKind::new_unchecked(row.name.clone()),
                    crate::ids::AgentSessionId::from(row.id.as_str()),
                ),
                row_index,
            )
        })
        .collect::<BTreeMap<AgentKey, usize>>();

    for (parent_key, children) in index.children() {
        let parent_user_turn_started_at = index
            .root(parent_key)
            .and_then(|parent| parent.user_turn_started_at);
        let all_newest = newest_by_id(children.iter().copied());
        let Some(row_index) = row_by_parent.get(parent_key).copied() else {
            for child in all_newest.values() {
                let child_key = (child.kind.clone(), child.agent_id.clone());
                if child.is_launched_child() && row_by_parent.contains_key(&child_key) {
                    continue;
                }
                let parent_id = child.parent_agent_id.as_deref().unwrap_or_default();
                // Transient projection state: the child was observed before its
                // parent's row materialized within this fold. Keep it locally
                // diagnosable without escalating an expected race.
                debug!(
                    target: "rimz::agent::lifecycle",
                    kind = %child.kind,
                    parent = parent_id,
                    child = %child.agent_id,
                    "subagent names a parent with no row — orphan, not rendered",
                );
            }
            continue;
        };
        // `row_by_parent` includes only rows whose card is an agent.
        let parent = rows[row_index]
            .as_agent_mut()
            .expect("row index contains only agent rows");
        let mut delegated_cost_usd = None;
        let mut children = all_newest.values().copied().collect::<Vec<_>>();
        children.sort_by(|a, b| {
            cmp_start_asc(a.registered_at, b.registered_at)
                .then_with(|| a.agent_id.cmp(&b.agent_id))
        });
        for child in children {
            if child.is_launched_child() {
                delegated_cost_usd = crate::agents::spending::sum_optional_cost(
                    delegated_cost_usd,
                    child_cost_usd(child),
                );
            }
            let Some(entry) = project_sub_agent_for_parent(
                child,
                index.agents(),
                live_pane(child),
                parent_user_turn_started_at,
                now,
                demotion,
                stalled_after_secs,
                no_request_after_secs,
            ) else {
                continue;
            };
            if !entry.prior_turn
                && entry.status == AgentStatus::Waiting
                && !delegated_waits.contains_key(parent_key)
            {
                let handle = entry.petname.clone().unwrap_or_else(|| entry.name.clone());
                // The no-request alert the line shows, so the wait names its reason and start.
                let alert = child
                    .no_request_alert(AgentStatus::Running, now, no_request_after_secs)
                    .filter(|(_, label)| entry.turn_error_label.as_ref() == Some(label));
                let detail = child
                    .open_ask
                    .as_ref()
                    .and_then(|ask| ask.detail.as_deref())
                    .and_then(crate::agents::single_line_description)
                    .or_else(|| alert.as_ref().map(|(_, label)| label.clone()))
                    .or_else(|| child.raised_ask.as_ref()?.detail());
                delegated_waits.insert(
                    parent_key.clone(),
                    DelegatedWait {
                        child_id: entry.id.clone(),
                        kind: entry.kind.clone(),
                        handle,
                        pane: entry.pane.clone(),
                        start: delegated_wait_start(child, alert.map(|(raised_at, _)| raised_at)),
                        detail,
                        own_turn_running: false,
                    },
                );
            }
            let park = (!entry.prior_turn)
                .then(|| launched_child_park(child, demotion, now))
                .flatten();
            if let Some((status, label)) = park
                && delegated_parks.get(parent_key).is_none_or(|(current, _)| {
                    *current == AgentStatus::Paused && status == AgentStatus::Failed
                })
            {
                let handle = entry.petname.as_deref().unwrap_or(&entry.name);
                delegated_parks.insert(parent_key.clone(), (status, format!("@{handle}: {label}")));
            }
            parent.sub_agents.push(entry);
        }
        parent.delegated_cost_usd = delegated_cost_usd;
    }
    for agent in rows.iter_mut().filter_map(SidebarRow::as_agent_mut) {
        agent.sub_agents.sort_by(|a, b| {
            cmp_start_asc(a.registered_at, b.registered_at).then_with(|| a.id.cmp(&b.id))
        });
    }
    DelegatedChildren {
        parks: delegated_parks,
        waits: delegated_waits,
    }
}

fn delegated_wait_start(child: &AgentState, alert_at: Option<Timestamp>) -> DelegatedWaitStart {
    if let Some(until) = child.permission_review_until() {
        return DelegatedWaitStart::Fixed(until);
    }
    if let Some(since) = child
        .open_ask
        .as_ref()
        .map(|ask| ask.since)
        .or(child.waiting_since)
    {
        return DelegatedWaitStart::Fixed(since);
    }
    if let Some(at) = alert_at {
        return DelegatedWaitStart::Fixed(at);
    }
    if let Some(ask) = child.raised_ask.as_ref() {
        return DelegatedWaitStart::Fixed(ask.since());
    }
    if let Some(settle) = child
        .context
        .as_ref()
        .and_then(crate::agents::AgentContext::resting_marker)
        && matches!(
            settle.outcome,
            TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed
        )
        && settle.at > child.last_activity
    {
        return DelegatedWaitStart::Refreshed(settle.at);
    }
    DelegatedWaitStart::Unknown
}

fn launched_child_park(
    child: &AgentState,
    demotion: &ParkDemotion,
    now: Timestamp,
) -> Option<(AgentStatus, String)> {
    if !child.is_launched_child() || child.ended_at.is_some() {
        return None;
    }
    let (class, error) = child.displayed_turn_error(now)?;
    if !class.pauses_turn() {
        return None;
    }
    let (status, _, label) = child.rowless_card(demotion, now);
    let label = label
        .or_else(|| error.label.clone())
        .unwrap_or_else(|| class.words().to_owned());
    Some((status, label))
}

fn newest_by_id<'a>(
    children: impl IntoIterator<Item = &'a AgentState>,
) -> BTreeMap<&'a str, &'a AgentState> {
    let mut newest = BTreeMap::<&str, &AgentState>::new();
    for child in children {
        newest
            .entry(child.agent_id.as_str())
            .and_modify(|current| {
                if child.last_activity > current.last_activity {
                    *current = child;
                }
            })
            .or_insert(child);
    }
    newest
}

fn provider_child_is_current(
    child: &AgentState,
    parent_user_turn_started_at: Option<Timestamp>,
    now: Timestamp,
) -> bool {
    let parent_id = child.parent_agent_id.as_deref().unwrap_or_default();
    let superseded =
        parent_user_turn_started_at.is_some_and(|started| started > child.last_activity);
    if child.status == AgentStatus::Running {
        if superseded {
            // Projection diagnostics stay at debug because persisted state
            // deterministically re-folds once per frame.
            debug!(
                target: "rimz::agent::lifecycle",
                kind = %child.kind,
                parent = parent_id,
                child = %child.agent_id,
                "running subagent superseded by a newer user turn — reaped",
            );
            return false;
        }
        if now.duration_since(child.last_activity).as_secs() >= GHOST_SESSION_TTL_SECS {
            debug!(
                target: "rimz::agent::lifecycle",
                kind = %child.kind,
                parent = parent_id,
                child = %child.agent_id,
                "subagent stuck running with no Stop past the ghost TTL — reaped",
            );
            return false;
        }
        return true;
    }
    !superseded
        && (parent_user_turn_started_at.is_some()
            || now.duration_since(child.last_activity).as_secs() < GHOST_SESSION_TTL_SECS)
}

fn child_reopenable(child: &AgentState) -> bool {
    child.is_launched_child() && child.resumable()
}

#[cfg(test)]
pub(in crate::store::snapshot) fn attach_sub_agents(
    rows: &mut [SidebarRow],
    agents: &[AgentState],
    now: Timestamp,
) {
    let index = AgentProjectionIndex::new(agents, rows);
    attach_sub_agents_indexed(
        rows,
        &index,
        |_| None,
        now,
        &ParkDemotion::default(),
        crate::config::AttentionConfig::default()
            .stalled_after_secs
            .get(),
        crate::config::AttentionConfig::default()
            .no_request_after_secs
            .get(),
    );
}

/// Advance each parent row's *displayed* `last_activity` to its freshest
/// child's, so the stall check, the inactive/archive sinks, ranking, and unread
/// all read a delegating parent as alive while its children work. Display-only
/// — the rollup's own `last_activity` is untouched. The pre-fold clock is
/// recorded on the raised row as `own_last_activity`, which the card's
/// cache-age pin reads: the parent's provider session is quiet for the whole
/// wait even though the delegated work is not.
pub(super) fn fold_child_activity_onto_parents(rows: &mut [SidebarRow]) {
    for row in rows.iter_mut() {
        let Some(agent) = row.as_agent() else {
            continue;
        };
        if agent.sub_agents.is_empty() {
            continue;
        }
        let status = agent.status;
        if matches!(status, AgentStatus::Waiting | AgentStatus::Failed) {
            continue;
        }
        if crate::agents::is_turn_dead(status, agent.context.as_ref(), row.last_activity) {
            continue;
        }
        let Some(freshest) = agent
            .current_sub_agents()
            .map(|child| child.last_activity)
            .max()
        else {
            continue;
        };
        if freshest <= row.last_activity {
            continue;
        }
        let own = std::mem::replace(&mut row.last_activity, freshest);
        // The same card the guard above matched — the mutable borrow only
        // starts here because reading the child clocks held the shared one.
        if let Some(card) = row.as_agent_mut() {
            card.own_last_activity = Some(own);
        }
    }
}

/// Project a child under its parent, applying the launched-child round rule
/// or the provider-native retention rule, and returning `None` when a
/// provider-native prior child is dropped.
#[expect(
    clippy::too_many_arguments,
    reason = "projection inputs stay explicit rather than adding a one-shot parameter struct"
)]
fn project_sub_agent_for_parent(
    child: &AgentState,
    agents: &[AgentState],
    pane: Option<PaneId>,
    parent_user_turn_started_at: Option<Timestamp>,
    now: Timestamp,
    demotion: &ParkDemotion,
    stalled_after_secs: u32,
    no_request_after_secs: u32,
) -> Option<SidebarSubAgent> {
    if !child.is_launched_child() {
        let prior_turn = !provider_child_is_current(child, parent_user_turn_started_at, now);
        if prior_turn
            && !matches!(
                child.display_rest_status(child.status),
                AgentStatus::Success | AgentStatus::Failed
            )
        {
            return None;
        }
        return Some(project_sub_agent(
            child,
            agents,
            pane,
            now,
            prior_turn,
            demotion,
            stalled_after_secs,
            no_request_after_secs,
        ));
    }
    let mut entry = project_sub_agent(
        child,
        agents,
        pane,
        now,
        false,
        demotion,
        stalled_after_secs,
        no_request_after_secs,
    );
    let at_rest = child.is_at_rest(
        entry.status,
        entry.phase,
        entry.compacting,
        entry.stalled,
        entry.finished_at,
    );
    entry.prior_turn = at_rest
        && parent_user_turn_started_at
            .is_some_and(|started| entry.rested_at.is_some_and(|rest| started > rest));
    Some(entry)
}

/// A child `AgentState` projected to the compact summary the parent's expanded
/// card paints. A live launched child takes the row's no-request alert ahead of its silence check,
/// as the alert outranks the stall on a row.
#[expect(
    clippy::too_many_arguments,
    reason = "projection inputs stay explicit rather than adding a one-shot parameter struct"
)]
fn project_sub_agent(
    child: &AgentState,
    agents: &[AgentState],
    pane: Option<PaneId>,
    now: Timestamp,
    prior_turn: bool,
    demotion: &ParkDemotion,
    stalled_after_secs: u32,
    no_request_after_secs: u32,
) -> SidebarSubAgent {
    let name = if child.is_launched_child() {
        child.profile.as_deref().map_or_else(
            || child.kind.as_str().to_owned(),
            |profile| crate::config::display_profile_name(profile).to_owned(),
        )
    } else {
        child
            .name_explicit
            .then(|| child.name.clone())
            .flatten()
            .filter(|name| !name.is_empty())
            .or_else(|| child.task.clone().filter(|task| !task.is_empty()))
            .unwrap_or_else(|| {
                debug!(
                    target: "rimz::agent::lifecycle",
                    kind = %child.kind,
                    child = %child.agent_id,
                    "subagent has no type label — rendering a degraded placeholder",
                );
                crate::agents::state::degraded_subagent_label(&child.agent_id)
            })
    };
    let verdict = child.nested_child_verdict(
        agents,
        demotion,
        now,
        stalled_after_secs,
        no_request_after_secs,
    );
    let started_at = child.subagent_started_at.or(child.registered_at);
    let tokens = child_tokens(child);
    let context_window = if matches!(tokens, Some(SubAgentTokens::Window(_))) {
        child
            .context
            .as_ref()
            .and_then(|context| context.tokens.as_ref())
            .and_then(|tokens| tokens.context_window_size)
            .or(child.usage.context_window)
    } else {
        None
    };
    let status = verdict.status;
    let phase = verdict.phase;
    let turn_error_label = verdict.turn_error_label;
    let finished_at = verdict.finished_at;
    let rested_at = verdict.rested_at;
    let activity = child.effective_last_activity();
    let lifted = activity > child.last_activity;
    let elapsed_secs = started_at.map(|started| {
        let until = if (child.status == AgentStatus::Running || lifted)
            && !matches!(status, AgentStatus::Success | AgentStatus::Failed)
        {
            now
        } else if lifted {
            activity
        } else if child.is_launched_child() && child.status == AgentStatus::Idle {
            rested_at.unwrap_or(child.last_activity)
        } else {
            child.finished_at.unwrap_or(child.last_activity)
        };
        until.duration_since(started).as_secs().max(0)
    });
    SidebarSubAgent {
        id: child.agent_id.to_string(),
        kind: child.kind.clone(),
        pane: child.is_launched_child().then_some(pane).flatten(),
        prior_turn,
        reopenable: child_reopenable(child),
        name,
        petname: child
            .is_launched_child()
            .then(|| child.name.clone())
            .flatten()
            .filter(|name| !name.is_empty()),
        provider_native: child.is_provider_subagent(),
        status,
        outcome: (!verdict.stalled
            && child.is_provider_subagent()
            && matches!(child.status, AgentStatus::Success | AgentStatus::Failed)
            && matches!(status, AgentStatus::Success | AgentStatus::Failed))
        .then_some(child.subagent_outcome)
        .flatten(),
        stalled: verdict.stalled,
        compacting: verdict.compacting,
        phase,
        turn_error_label,
        task: child.task.clone(),
        first_prompt: child.first_prompt.clone(),
        profile: child.profile.clone(),
        lane: child
            .lane
            .as_ref()
            .and_then(Lane::name)
            .map(ToString::to_string),
        model: child.model.clone(),
        fast: child.is_launched_child() && child.fast_mode(),
        effort: child.effort.clone(),
        description: child
            .subagent_description
            .clone()
            .or_else(|| child.description.clone()),
        tokens,
        context_window,
        compaction_count: child.compaction_count,
        cost_usd: child_cost_usd(child),
        elapsed_secs,
        started_at,
        finished_at,
        rested_at,
        last_activity: activity,
        quiet_since: {
            let quiet_since = child.quiet_since();
            (quiet_since > activity).then_some(quiet_since)
        },
        registered_at: child.registered_at,
    }
}

#[cfg(test)]
pub(in crate::store::snapshot) fn sub_agent_from_state(
    child: &AgentState,
    now: Timestamp,
    prior_turn: bool,
    stalled_after_secs: u32,
) -> SidebarSubAgent {
    project_sub_agent(
        child,
        &[],
        None,
        now,
        prior_turn,
        &ParkDemotion::default(),
        stalled_after_secs,
        crate::config::AttentionConfig::default()
            .no_request_after_secs
            .get(),
    )
}

/// Prefer window occupancy; otherwise use the session spend fold or an
/// explicitly whole-run provider total, never an untyped per-call reading.
fn child_tokens(child: &AgentState) -> Option<SubAgentTokens> {
    if let Some(tokens) = child
        .context_fill()
        .filter(|fill| {
            fill.is_measured()
                && (fill.call().is_some()
                    || child
                        .joined_context_reading()
                        .is_some_and(JoinedContextReading::is_sidecar)
                    || child.usage.has_marked_reading())
        })
        .and_then(ContextFill::tokens)
        .filter(|tokens| *tokens > 0)
    {
        return Some(SubAgentTokens::Window(tokens));
    }
    child
        .context
        .as_ref()
        .and_then(|context| context.tokens.as_ref())
        .and_then(|tokens| tokens.session_usage.as_ref())
        .map(AgentSessionUsage::displayed_total_tokens)
        // Keep this type explicit: rust-analyzer 1.97.1's SCIP inlay-hints
        // pass panics in hir-ty/src/infer/callee.rs when inferring this
        // `Option::filter` closure through the iterator-style chain.
        .filter(|total: &u64| *total > 0)
        .or(child.usage.run_total_tokens.filter(|tokens| *tokens > 0))
        .map(SubAgentTokens::Total)
}

fn child_cost_usd(child: &AgentState) -> Option<f64> {
    child.subagent_cost_usd.or_else(|| {
        child
            .is_launched_child()
            .then(|| {
                child
                    .context
                    .as_ref()
                    .and_then(|context| context.cost.as_ref())
                    .and_then(|cost| cost.total_cost_usd)
            })
            .flatten()
    })
}
