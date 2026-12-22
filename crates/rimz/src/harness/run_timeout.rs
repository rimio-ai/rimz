//! Producer-side supervised-run deadline detection.
//!
//! This module only reads durable run records and spawns a hidden CLI helper.
//! The helper owns the locked mutation, wakeup, and pane reclamation so the
//! sidebar producer remains read-only on the store.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::deadline::{
    interrupt_evidence, interrupt_expired, kill_due, stop_due_by_pane, turn_start_evidence,
};
use crate::agents::{AgentState, AgentStatus};
use crate::ids::{RunId, WorkspaceId};
use crate::store::run::{RunListing, RunRecord};
use crate::{RuntimePaths, StatePaths};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTimeoutRequest {
    pub workspace_id: WorkspaceId,
    pub run_id: RunId,
    /// The settle instant of the Interrupted marker the host read on the
    /// run's child card, for the helper to open the run's interrupt hold at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started_at: Option<Timestamp>,
}

/// Detect overdue non-terminal runs, expired interrupt holds and unrecorded
/// interrupt markers, and ask short-lived helpers to settle them.
pub(crate) fn enforce(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    agents: &[AgentState],
    now: Timestamp,
) -> Option<RunListing> {
    let records = match crate::harness::run::listing(paths) {
        Ok(records) => records,
        Err(err) => {
            tracing::debug!(
                workspace = %runtime.workspace_id,
                error = &err as &dyn std::error::Error,
                "sidebar: failed to read supervised runs for timeout enforcement",
            );
            return None;
        }
    };
    for request in records
        .iter()
        .filter_map(|record| due_request(&runtime.workspace_id, record, agents, now))
    {
        spawn_timeout_helper(runtime, &request);
    }
    Some(records)
}

/// The helper request `record` is owed this pass, if any.
fn due_request(
    workspace_id: &WorkspaceId,
    record: &RunRecord,
    agents: &[AgentState],
    now: Timestamp,
) -> Option<RunTimeoutRequest> {
    let interrupted_at = interrupt_evidence(record, agents);
    let turn_started_at = turn_start_evidence(record, agents);
    (kill_due(record, now)
        || interrupt_expired(record, now)
        || interrupted_at.is_some()
        || turn_started_at.is_some()
        || (stop_due_by_pane(record, now) && !child_awaits_input(record, agents, now)))
    .then(|| RunTimeoutRequest {
        workspace_id: workspace_id.clone(),
        run_id: record.run_id.clone(),
        interrupted_at,
        turn_started_at,
    })
}

/// Whether `record`'s child waits on its user, which refuses an unforced
/// interrupt: its stop is left to the hook, which carries it once answered.
fn child_awaits_input(record: &RunRecord, agents: &[AgentState], now: Timestamp) -> bool {
    record
        .agent_id
        .as_ref()
        .and_then(|id| crate::store::snapshot::find_agent(agents, record.kind.as_str(), id))
        .is_some_and(|child| {
            child.effective_status(now) == AgentStatus::Waiting
                || child.is_reviewing_permission(now)
        })
}

fn spawn_timeout_helper(runtime: &RuntimePaths, request: &RunTimeoutRequest) {
    let args = crate::child_process::agent_helper_argv("run-timeout", request);
    if let Err(err) =
        crate::child_process::spawn_detached_rimz(runtime, args, "supervised-run-timeout")
    {
        tracing::debug!(
            workspace = %runtime.workspace_id,
            run_id = %request.run_id,
            error = &err as &dyn std::error::Error,
            "sidebar: failed to spawn supervised run timeout helper",
        );
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::agents::PermissionMode;
    use crate::ids::{AgentKind, WorkspaceId};
    use crate::store::run::RunStatus;

    fn record() -> RunRecord {
        RunRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/tmp/run-timeout")),
            AgentKind::new_unchecked("codex"),
            PermissionMode::Auto,
            "task".to_owned(),
            PathBuf::from("/tmp/run-timeout"),
        )
    }

    #[test]
    fn only_nonterminal_records_past_their_deadline_are_overdue() {
        let now = Timestamp::now();
        let mut run = record();
        assert!(!kill_due(&run, now));

        run.deadline_at = Some(now - Duration::from_secs(1));
        assert!(kill_due(&run, now));

        run.status = RunStatus::Completed;
        assert!(!kill_due(&run, now));

        run.status = RunStatus::Running;
        run.deadline_at = Some(now + Duration::from_secs(1));
        assert!(!kill_due(&run, now));
    }

    #[test]
    fn a_pass_asks_a_helper_for_an_expired_hold_and_carries_a_fresh_marker() {
        let workspace = record().workspace_id;
        let now = Timestamp::now();
        let mut run = record();
        run.subagent = true;
        run.status = RunStatus::Running;
        run.agent_id = Some("child".into());
        assert_eq!(due_request(&workspace, &run, &[], now), None);

        let mut child = AgentState::stub("codex", "child", crate::agents::AgentStatus::Running);
        child.last_activity = now - Duration::from_secs(10);
        let mut context = crate::agents::AgentContext::new("codex", now);
        context.settle = Some(crate::agents::context::TurnSettle {
            at: now - Duration::from_secs(5),
            outcome: crate::agents::context::TurnSettleOutcome::Interrupted,
        });
        child.context = Some(context);
        let request = due_request(&workspace, &run, std::slice::from_ref(&child), now)
            .expect("a marker asks for a stamp");
        assert_eq!(request.interrupted_at, Some(now - Duration::from_secs(5)));

        run.interrupted_at = Some(now - Duration::from_secs(5));
        assert_eq!(
            due_request(&workspace, &run, std::slice::from_ref(&child), now),
            None,
            "a stamped run is not selected again inside its window"
        );
        let request = due_request(&workspace, &run, &[child], now + Duration::from_secs(55))
            .expect("an expired hold asks for its settle");
        assert_eq!(request.interrupted_at, None);
    }

    #[test]
    fn a_child_waiting_on_input_is_asked_for_no_stop_on_any_kind() {
        let workspace = record().workspace_id;
        let now = Timestamp::now();
        let mut run = record();
        run.subagent = true;
        run.status = RunStatus::Running;
        run.agent_id = Some("child".into());
        run.deadline_at = Some(now - Duration::from_secs(11));
        run.grace = Some(Duration::from_secs(180));
        let mut child = AgentState::stub("codex", "child", crate::agents::AgentStatus::Running);
        assert!(due_request(&workspace, &run, std::slice::from_ref(&child), now).is_some());

        child.status = crate::agents::AgentStatus::Waiting;
        assert_eq!(
            due_request(&workspace, &run, std::slice::from_ref(&child), now),
            None,
            "the hook carries the stop once the child is answered"
        );
        run.deadline_at = Some(now - Duration::from_secs(181));
        assert!(
            due_request(&workspace, &run, std::slice::from_ref(&child), now).is_some(),
            "the kill is still asked for"
        );

        run.deadline_at = Some(now - Duration::from_secs(11));
        run.kind = AgentKind::new_unchecked("kimi");
        child.kind = AgentKind::new_unchecked("kimi");
        assert_eq!(
            due_request(&workspace, &run, std::slice::from_ref(&child), now),
            None,
            "every kind's stop is an interrupt, withheld while its child awaits input"
        );
        child.status = crate::agents::AgentStatus::Running;
        assert!(due_request(&workspace, &run, &[child], now).is_some());
    }

    #[test]
    fn recorded_main_request_closes_hold_blocks_older_marker_and_ignores_pings() {
        let workspace = record().workspace_id;
        let now = Timestamp::now();
        let mut run = record();
        run.kind = AgentKind::new_unchecked("claude");
        run.subagent = true;
        run.status = RunStatus::Running;
        run.agent_id = Some("child".into());
        run.interrupted_at = Some(now - Duration::from_secs(10));

        let mut child = AgentState::stub("claude", "child", crate::agents::AgentStatus::Running);
        child.last_activity = now - Duration::from_secs(20);
        let mut context = crate::agents::AgentContext::new("claude", now);
        context.settle = Some(crate::agents::context::TurnSettle {
            at: now - Duration::from_secs(10),
            outcome: crate::agents::context::TurnSettleOutcome::Interrupted,
        });
        context.recorded_request_at = Some(now - Duration::from_secs(5));
        child.context = Some(context);

        let request = due_request(&workspace, &run, std::slice::from_ref(&child), now)
            .expect("newer main request closes the hold");
        assert_eq!(request.turn_started_at, Some(now - Duration::from_secs(5)));
        assert_eq!(request.interrupted_at, None);

        let mut after_tool = child.clone();
        after_tool.last_activity = now - Duration::from_secs(2);
        after_tool.last_tool_at = Some(now - Duration::from_secs(2));
        let request = due_request(&workspace, &run, std::slice::from_ref(&after_tool), now)
            .expect("first tool event does not prevent closing the open hold");
        assert_eq!(request.turn_started_at, Some(now - Duration::from_secs(5)));

        let mut no_hold = run.clone();
        no_hold.interrupted_at = None;
        assert_eq!(
            due_request(&workspace, &no_hold, std::slice::from_ref(&child), now),
            None,
            "a marker older than the newest main request opens no hold"
        );

        let mut open_ping = child.clone();
        open_ping.ping_turn = true;
        open_ping.ping_opened_at = Some(now - Duration::from_secs(6));
        assert_eq!(
            due_request(&workspace, &run, std::slice::from_ref(&open_ping), now),
            None,
            "an open ping's request closes nothing"
        );
        let mut closed_ping = child.clone();
        closed_ping.ping_opened_at = Some(now - Duration::from_secs(6));
        closed_ping.pinged_at = Some(now - Duration::from_secs(4));
        assert_eq!(
            due_request(&workspace, &run, std::slice::from_ref(&closed_ping), now),
            None,
            "a closed ping's request closes nothing"
        );

        let mut after_close = no_hold.clone();
        after_close.turn_opened_at = Some(now - Duration::from_secs(5));
        let mut second_esc = child.clone();
        second_esc.context.as_mut().unwrap().settle = Some(crate::agents::context::TurnSettle {
            at: now - Duration::from_secs(2),
            outcome: crate::agents::context::TurnSettleOutcome::Interrupted,
        });
        let request = due_request(&workspace, &after_close, &[second_esc], now)
            .expect("a second Esc after the lost prompt opens a new hold");
        assert_eq!(request.interrupted_at, Some(now - Duration::from_secs(2)));
        assert_eq!(request.turn_started_at, None);

        let mut expired_with_stop = run.clone();
        expired_with_stop.interrupted_at = Some(now - Duration::from_secs(70));
        expired_with_stop.deadline_at = Some(now - Duration::from_secs(15));
        expired_with_stop.grace = Some(Duration::from_secs(180));
        let request = due_request(&workspace, &expired_with_stop, &[child], now)
            .expect("stop rung pass still carries the newer turn start");
        assert_eq!(request.turn_started_at, Some(now - Duration::from_secs(5)));
    }
}
