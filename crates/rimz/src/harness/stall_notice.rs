//! A launched child silent mid-turn, never started, or stopped on a turn error
//! nothing will retry, and its one parent notice per run.
//!
//! Evaluation reads the producer's heartbeat-folded agents. Durable claims,
//! messages and assists belong to the detached helper, not the sidebar graph.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::park_notice::Continuation;
use crate::RuntimePaths;
use crate::agents::state::{ChildSilence, ChildStall};
use crate::agents::{AgentState, ParkDemotion, TurnErrorClass};
use crate::ids::{RunId, WorkspaceId};
use crate::store::run::{ReportTo, RunRecord};
use crate::store::snapshot::find_agent;
use crate::utils::time::format_duration_coarse;

/// Grace period past `stalled_after_secs` before a mid-turn silent child's
/// parent is notified, giving the stall interrupt a minute to wake the child.
const MID_TURN_SETTLE_SECS: u64 = 60;

fn default_no_request_after_secs() -> u32 {
    crate::config::AttentionConfig::default()
        .no_request_after_secs
        .get()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StallNoticeRequest {
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    pub stalled_after_secs: u32,
    /// Configured `[agents.attention] no_request_after_secs` so a delegating child's
    /// no-request grandchild reads as waiting in the helper too.
    #[serde(default = "default_no_request_after_secs")]
    pub no_request_after_secs: u32,
    /// What continues the child's overload pause, read by the host pass.
    pub continuation: Continuation,
}

/// An open child whose silence has not yet been reported to its live parent.
pub struct UnnoticedStall<'a> {
    pub child: &'a AgentState,
    pub parent: &'a AgentState,
    pub silent_secs: u64,
    cause: Cause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    Silent(ChildStall),
    /// A displayed turn error that nothing will retry.
    Stopped,
}

/// Select a launcher-reporting run's unnoticed stall from heartbeat-folded
/// agents. Mid-turn silence waits 60 seconds past `stalled_after_secs` so the
/// stall interrupt has a minute to wake the child; never-started and
/// stopped-on-error children are due at `stalled_after_secs`.
/// `no_request_after_secs` governs whether a delegating child's launched
/// grandchild reads as waiting on a missing model request instead of silent.
/// `continuation` is asked only for a child paused on an overload.
pub fn unnoticed_stall<'a>(
    run: &RunRecord,
    agents: &'a [AgentState],
    demotion: &ParkDemotion,
    now: Timestamp,
    stalled_after_secs: u32,
    no_request_after_secs: u32,
    continuation: impl FnOnce(&AgentState) -> Continuation,
) -> Option<UnnoticedStall<'a>> {
    if !run.subagent
        || run.report_to != ReportTo::Launcher
        || run.status.is_terminal()
        || run.stall_noticed_at.is_some()
    {
        return None;
    }
    let child = match &run.agent_id {
        Some(id) => find_agent(agents, run.kind.as_str(), id)?,
        None => {
            let name = run.agent_name.as_deref()?;
            agents.iter().find(|child| {
                child.kind == run.kind
                    && child.name.as_deref() == Some(name)
                    && child.is_launched_child()
                    && child.ended_at.is_none()
            })?
        }
    };
    let (silent_secs, cause) = match stopped_for(child, now, stalled_after_secs, continuation) {
        Some(silent_secs) => (silent_secs, Cause::Stopped),
        None => {
            let ChildSilence::Stalled(silent_secs, cause) = child.silent_child_for(
                agents,
                demotion,
                now,
                stalled_after_secs,
                no_request_after_secs,
            )?
            else {
                return None;
            };
            let provisional = run.agent_id.is_none() && child.agent_id.is_provisional();
            let cause = if provisional {
                ChildStall::NeverStarted
            } else {
                cause
            };
            if cause == ChildStall::MidTurn
                && silent_secs < u64::from(stalled_after_secs) + MID_TURN_SETTLE_SECS
            {
                return None;
            }
            (silent_secs, Cause::Silent(cause))
        }
    };
    let parent = crate::address::launched_parent(agents, child)
        .filter(|parent| parent.ended_at.is_none())?;
    Some(UnnoticedStall {
        child,
        parent,
        silent_secs,
        cause,
    })
}

/// Silence seconds at the stall window for an open child whose displayed turn
/// error is not a provider limit and that nothing will retry: one displayed as
/// failed, or paused on an overload whose auto-continue is off or spent. The
/// park notice owns limit pauses, and auto-continue owns an overload pause
/// with retries left. Silence runs from [`AgentState::quiet_since`], so an
/// answered wait or an error that cleared a waiting settle marker restarts the
/// window from that moment.
fn stopped_for(
    child: &AgentState,
    now: Timestamp,
    stalled_after_secs: u32,
    continuation: impl FnOnce(&AgentState) -> Continuation,
) -> Option<u64> {
    if child.parent_agent_id.is_none() || child.ended_at.is_some() {
        return None;
    }
    let stopped = match child.displayed_turn_error(now)?.0 {
        TurnErrorClass::PausedRateLimit | TurnErrorClass::PausedSpendLimit => false,
        TurnErrorClass::PausedOverloaded => continuation(child) != Continuation::On,
        TurnErrorClass::Failed | TurnErrorClass::Unknown | TurnErrorClass::NotEntitled => true,
    };
    let silent_secs = now.duration_since(child.quiet_since()).as_secs();
    (stopped && silent_secs >= i64::from(stalled_after_secs)).then_some(silent_secs as u64)
}

#[expect(
    clippy::too_many_arguments,
    reason = "test seam mirrors notify_parents with an injected continuation reader and spawner"
)]
fn notify_parents_with(
    runs: &[RunRecord],
    agents: &[AgentState],
    demotion: &ParkDemotion,
    workspace_id: &WorkspaceId,
    now: Timestamp,
    config: &crate::config::MachineConfig,
    mut continuation: impl FnMut(&AgentState) -> Continuation,
    mut spawn: impl FnMut(&StallNoticeRequest),
) {
    if !config.harness.stall_nudge {
        return;
    }
    let stalled_after_secs = config.agents.attention.stalled_after_secs.get();
    let no_request_after_secs = config.agents.attention.no_request_after_secs.get();
    for run in runs {
        if let Some(stall) = unnoticed_stall(
            run,
            agents,
            demotion,
            now,
            stalled_after_secs,
            no_request_after_secs,
            &mut continuation,
        ) {
            spawn(&StallNoticeRequest {
                workspace_id: workspace_id.clone(),
                run_id: run.run_id.clone(),
                stalled_after_secs,
                no_request_after_secs,
                continuation: continuation(stall.child),
            });
        }
    }
}

/// Ask one helper per unnoticed stall; the helper's locked claim deduplicates ticks.
#[expect(
    clippy::too_many_arguments,
    reason = "host pass hands its shared capacities, config, and resume outcomes directly"
)]
pub(crate) fn notify_parents(
    runs: &[RunRecord],
    agents: &[AgentState],
    runtime: &RuntimePaths,
    capacities: &super::cache_keepalive::RoomCapacities<'_>,
    now: Timestamp,
    config: &crate::config::MachineConfig,
    store: Option<&crate::store::Store>,
    outcomes: &[crate::store::snapshot::ResumeOutcome],
) {
    if !config.harness.stall_nudge {
        return;
    }
    let any_candidate = runs.iter().any(|run| {
        run.subagent
            && run.report_to == ReportTo::Launcher
            && !run.status.is_terminal()
            && run.stall_noticed_at.is_none()
    });
    if !any_candidate {
        return;
    }
    let demotion = capacities.park_demotion(now);
    notify_parents_with(
        runs,
        agents,
        &demotion,
        &runtime.workspace_id,
        now,
        config,
        super::park_notice::continuation_reader(agents, runtime, config, store, outcomes),
        |request| {
            let args = crate::child_process::agent_helper_argv("stall-notice", request);
            if let Err(err) =
                crate::child_process::spawn_detached_rimz(runtime, args, "subagent-stall-notice")
            {
                tracing::debug!(workspace = %runtime.workspace_id, run_id = %request.run_id, error = &err as &dyn std::error::Error, "sidebar: failed to spawn subagent stall notice helper");
            }
        },
    );
}

/// Name the silent or stopped child, the still-open run, and the parent's moves.
pub fn text(stall: &UnnoticedStall<'_>, run: &RunRecord, now: Timestamp) -> String {
    let child = stall.child;
    let silent_secs = stall.silent_secs;
    let handle = format!(
        "@{}",
        child
            .name
            .clone()
            .unwrap_or_else(|| child.agent_id.to_string())
    );
    let silence = format_duration_coarse(i64::try_from(silent_secs).unwrap_or(i64::MAX));
    let activity = match stall.cause {
        Cause::Silent(ChildStall::MidTurn) => match &child.stall_interrupt {
            Some(mark) => {
                let interrupted_at = mark.typed_at.unwrap_or(mark.queued_at);
                let ago = format_duration_coarse(now.duration_since(interrupted_at).as_secs());
                format!("is still silent ({silence}) after RimZ interrupted it once {ago} ago")
            }
            None => format!("has been silent for {silence} and is still running"),
        },
        Cause::Silent(ChildStall::NeverStarted) => {
            format!("has not started its first turn for {silence}")
        }
        Cause::Stopped => {
            let reason = child.displayed_turn_error_label(now).unwrap_or_default();
            format!("stopped on a turn error {silence} ago: \"{reason}\"")
        }
    };
    let deadline = match run.deadline_at {
        Some(at) if at > now => format!(
            " until its deadline in {}",
            format_duration_coarse(at.duration_since(now).as_secs())
        ),
        Some(_) => ", past its deadline, until it is stopped".to_owned(),
        None => String::new(),
    };
    let moves = match stall.cause {
        Cause::Silent(_) => "RimZ will not stop it: look with",
        Cause::Stopped => "RimZ will not continue it: look with",
    };
    let resume = match stall.cause {
        Cause::Silent(_) => String::new(),
        Cause::Stopped => format!(" continue it with `rimz message {handle} \"continue\"`,"),
    };
    format!(
        "{handle} {activity}; its pane is open. Its run stays open{deadline}. {moves} `rimz pane capture {handle}`,{resume} stop it with `rimz subagents stop {handle}`, or relaunch the task elsewhere."
    )
}

#[cfg(test)]
mod tests;
