//! Pure deadline ladder policy shared by the hook consumer and read-only producer.

use jiff::Timestamp;
use std::time::Duration;

use crate::agents::context::TurnSettleOutcome;
use crate::agents::{AgentState, settled_outcome};
use crate::store::run::{RunLifecycle, RunRecord, RunStatus};
use crate::store::snapshot::find_agent;
use crate::utils::time::format_duration_compact;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rung {
    /// `of` is the run's timeout on every warning but the last, which asks the child to wrap up.
    Warn {
        at: Timestamp,
        remaining: Duration,
        of: Option<Duration>,
    },
    Stop {
        at: Timestamp,
    },
}

impl Rung {
    pub(super) fn at(&self) -> Timestamp {
        match self {
            Self::Warn { at, .. } | Self::Stop { at } => *at,
        }
    }

    /// The rung's text; `result_file` is a result-file run's file as its subagent sees it
    /// (`harness::run::result_file::seen`), which the wrap-up and the stop name.
    pub fn text(&self, result_file: Option<&std::path::Path>) -> String {
        match (self, result_file) {
            (Self::Warn { remaining, of: Some(timeout), .. }, _) => format!(
                "{} of {} left. Don't start new investigation; if the task can be finished in a few more steps, finish it, otherwise prepare to report.",
                remaining_label(*remaining),
                format_duration_compact(*timeout)
            ),
            (Self::Warn { remaining, of: None, .. }, None) => format!(
                "{} left. Wrap up now: finish only what is in flight, then report what is done, what is unverified, and what remains.",
                remaining_label(*remaining)
            ),
            (Self::Warn { remaining, of: None, .. }, Some(path)) => format!(
                "{} left. Wrap up now: finish only what is in flight, then write what is done, what is unverified, and what remains to `{}`.",
                remaining_label(*remaining),
                path.display()
            ),
            (Self::Stop { .. }, None) => "Time is up. Stop now and report what is done, what is unverified, and what remains. End your turn.".to_owned(),
            (Self::Stop { .. }, Some(path)) => format!(
                "Time is up. Stop now and write what is done, what is unverified, and what remains to `{}`. End your turn.",
                path.display()
            ),
        }
    }
}

pub fn kill_at(record: &RunRecord) -> Option<Timestamp> {
    record
        .deadline_at
        .map(|at| at + record.grace.unwrap_or_default())
}

/// The latest crossed rung not yet claimed; `warn` is stored largest offset
/// first, so its rungs come in time order and a missed one is skipped.
pub(super) fn due_rung(record: &RunRecord, now: Timestamp) -> Option<Rung> {
    if !matches!(record.status, RunStatus::Pending | RunStatus::Running)
        || !kill_at(record).is_some_and(|kill| kill > now)
    {
        return None;
    }
    let deadline = record.deadline_at?;
    let rung = if deadline <= now {
        Rung::Stop { at: deadline }
    } else {
        let (index, offset) = record
            .warn
            .iter()
            .enumerate()
            .rev()
            .find(|(_, offset)| deadline - **offset <= now)?;
        let remaining = Duration::from_secs(deadline.duration_since(now).as_secs().max(0) as u64);
        Rung::Warn {
            at: deadline - *offset,
            remaining,
            of: (index + 1 != record.warn.len()).then(|| record.timeout.unwrap_or_default()),
        }
    };
    (Some(rung.at()) > record.deadline_notice_at).then_some(rung)
}

pub fn kill_due(record: &RunRecord, now: Timestamp) -> bool {
    matches!(record.status, RunStatus::Pending | RunStatus::Running)
        && kill_at(record).is_some_and(|deadline| deadline <= now)
}

fn remaining_label(remaining: Duration) -> String {
    let seconds = remaining.as_secs();
    if seconds >= 60 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

/// The longest the host leaves the stop rung to a kind's hook before it types
/// the stop and presses the kind's interrupt key itself.
const HOOK_STOP_LEAD: Duration = Duration::from_secs(10);

/// How long after the deadline the host sends the stop rung itself, as an interrupt: a kind
/// whose hook context carries the stop gets the lead to carry it first.
fn host_stop_delay(record: &RunRecord) -> Duration {
    let hook = crate::agents::definition_by_kind(record.kind.as_str()).is_ok_and(|agent| {
        agent
            .spec()
            .capabilities
            .hook_context
            .is_some_and(|reply| reply.carries_stop())
    });
    if hook {
        HOOK_STOP_LEAD.min(record.grace.unwrap_or_default() / 2)
    } else {
        Duration::ZERO
    }
}

pub fn stop_due_by_pane(record: &RunRecord, now: Timestamp) -> bool {
    let delay = host_stop_delay(record);
    matches!(due_rung(record, now), Some(Rung::Stop { at }) if at + delay <= now)
}

/// How long an interrupted subagent turn holds its run open for a new turn.
pub(super) const INTERRUPT_WINDOW: Duration = Duration::from_secs(60);

/// Whether interrupt evidence at `at` opens a hold on `record`: a running
/// `rimz subagents` turn run (not a peer run) with no hold open,
/// whose newest folded `TurnStarted` came before `at`.
pub(super) fn opens_interrupt_hold(record: &RunRecord, at: Timestamp) -> bool {
    record.status == RunStatus::Running
        && holds_interrupts(record)
        && record.interrupted_at.is_none()
        && record.turn_opened_at.is_none_or(|opened| at > opened)
}

/// The runs an interrupt holds open: `rimz subagents` turn runs. Print, peer,
/// team, session and workflow runs fold an interrupt as they always did.
pub(super) fn holds_interrupts(record: &RunRecord) -> bool {
    record.subagent && record.lifecycle == RunLifecycle::Turn && record.peer.is_none()
}

/// Whether the run holds a claimed Stop rung for its current deadline. A
/// limit hold moves both stamps together and keeps the claim; a reopen rearms
/// the deadline and clears the claim, so a stop queued before it is stale.
pub(crate) fn stop_claimed(record: &RunRecord) -> bool {
    record
        .deadline_at
        .is_some_and(|deadline| record.deadline_notice_at >= Some(deadline))
}

/// Whether an interrupt hold has outlived its window with no new turn, and so
/// settles the run canceled. A claimed Stop rung leaves the run to the kill,
/// and so does a due kill.
pub fn interrupt_expired(record: &RunRecord, now: Timestamp) -> bool {
    record.status == RunStatus::Running
        && record
            .interrupted_at
            .is_some_and(|at| now >= at + INTERRUPT_WINDOW)
        && !stop_claimed(record)
        && !kill_due(record, now)
}

/// The settle instant of an Interrupted marker on `record`'s child card that
/// would open a hold, for the room host to pass to its helper. A stop RimZ made
/// (`AgentState::ends_turn_for_rimz`) or a marker no newer than the child's
/// newest recorded main request opens none.
pub(super) fn interrupt_evidence(record: &RunRecord, agents: &[AgentState]) -> Option<Timestamp> {
    let child = find_agent(agents, record.kind.as_str(), record.agent_id.as_ref()?)?;
    let context = child.context.as_ref();
    if settled_outcome(child.status, context, child.last_activity)
        != Some(TurnSettleOutcome::Interrupted)
    {
        return None;
    }
    let at = context?.resting_marker()?.at;
    (!child.ends_turn_for_rimz(at)
        && child
            .recorded_main_request_at()
            .is_none_or(|request| at > request)
        && opens_interrupt_hold(record, at))
    .then_some(at)
}

pub(super) fn turn_start_evidence(record: &RunRecord, agents: &[AgentState]) -> Option<Timestamp> {
    if record.status != RunStatus::Running || !holds_interrupts(record) {
        return None;
    }
    let interrupted_at = record.interrupted_at?;
    let child = find_agent(agents, record.kind.as_str(), record.agent_id.as_ref()?)?;
    child
        .recorded_main_request_at()
        .filter(|&at| at > interrupted_at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::PermissionMode;
    use crate::ids::{AgentKind, WorkspaceId};
    use crate::store::run::RunStatus;
    use std::time::Duration;

    fn record() -> RunRecord {
        let mut record = RunRecord::new(
            WorkspaceId::from_project_root(std::path::Path::new("/tmp/deadline")),
            AgentKind::new_unchecked("claude"),
            PermissionMode::Auto,
            "task".into(),
            "/tmp/deadline".into(),
        );
        record.started_at = "2026-01-01T00:00:00Z".parse().unwrap();
        record.timeout = Some(Duration::from_secs(1800));
        record.deadline_at = Some(record.started_at + Duration::from_secs(1800));
        record.grace = Some(Duration::from_secs(180));
        record.warn = vec![Duration::from_secs(360), Duration::from_secs(180)];
        record
    }

    #[test]
    fn latest_crossed_rung_skips_missed_warnings_and_reports_actual_time() {
        let mut record = record();
        let deadline = record.deadline_at.unwrap();
        let first = due_rung(&record, deadline - Duration::from_secs(299)).unwrap();
        assert_eq!(first.at(), deadline - Duration::from_secs(360));
        assert_eq!(
            first.text(None),
            "4m of 30m left. Don't start new investigation; if the task can be finished in a few more steps, finish it, otherwise prepare to report."
        );
        record.deadline_notice_at = Some(first.at());
        assert_eq!(due_rung(&record, deadline - Duration::from_secs(200)), None);
        let last = due_rung(&record, deadline - Duration::from_secs(120)).unwrap();
        assert_eq!(
            last.text(None),
            "2m left. Wrap up now: finish only what is in flight, then report what is done, what is unverified, and what remains."
        );
        assert!(matches!(
            due_rung(&record, deadline),
            Some(Rung::Stop { .. })
        ));
        record.deadline_notice_at = None;
        assert_eq!(
            due_rung(&record, deadline - Duration::from_secs(120)),
            Some(last)
        );
    }

    #[test]
    fn a_result_file_run_writes_its_wrap_up_and_its_stop_to_its_file() {
        let record = record();
        let deadline = record.deadline_at.unwrap();
        let file = std::path::Path::new("/tmp/child.output");
        let first = due_rung(&record, deadline - Duration::from_secs(299)).unwrap();
        assert_eq!(first.text(Some(file)), first.text(None));
        let last = due_rung(&record, deadline - Duration::from_secs(120)).unwrap();
        assert_eq!(
            last.text(Some(file)),
            "2m left. Wrap up now: finish only what is in flight, then write what is done, what is unverified, and what remains to `/tmp/child.output`."
        );
        let stop = due_rung(&record, deadline).unwrap();
        assert_eq!(
            stop.text(Some(file)),
            "Time is up. Stop now and write what is done, what is unverified, and what remains to `/tmp/child.output`. End your turn."
        );
        assert_eq!(
            stop.text(None),
            "Time is up. Stop now and report what is done, what is unverified, and what remains. End your turn."
        );
    }

    #[test]
    fn grace_bounds_delivery_and_terminal_runs_have_no_due_rungs() {
        let mut record = record();
        let deadline = record.deadline_at.unwrap();
        assert_eq!(kill_at(&record), Some(deadline + Duration::from_secs(180)));
        assert!(!kill_due(&record, deadline));
        let kill = deadline + Duration::from_secs(180);
        assert!(kill_due(&record, kill));
        assert_eq!(due_rung(&record, kill), None);
        record.status = RunStatus::Completed;
        assert!(!kill_due(&record, kill));
        assert_eq!(due_rung(&record, deadline), None);
    }

    #[test]
    fn old_records_kill_at_deadline_and_empty_warn_has_only_stop() {
        let mut record = record();
        let deadline = record.deadline_at.unwrap();
        record.warn.clear();
        assert_eq!(due_rung(&record, deadline - Duration::from_secs(1)), None);
        assert_eq!(
            due_rung(&record, deadline),
            Some(Rung::Stop { at: deadline })
        );
        record.grace = None;
        assert_eq!(kill_at(&record), Some(deadline));
        assert_eq!(due_rung(&record, deadline), None);
        assert!(kill_due(&record, deadline));
        record.deadline_at = None;
        assert_eq!(kill_at(&record), None);
        assert_eq!(due_rung(&record, deadline), None);
    }

    fn held(at: Timestamp) -> RunRecord {
        let mut record = record();
        record.subagent = true;
        record.status = RunStatus::Running;
        record.interrupted_at = Some(at);
        record
    }

    #[test]
    fn a_stop_stays_claimed_through_a_limit_hold_and_not_through_a_rearm() {
        let mut record = record();
        assert!(!stop_claimed(&record));
        record.deadline_notice_at = record.deadline_at;
        assert!(stop_claimed(&record));
        let held = Duration::from_secs(300);
        record.deadline_at = record.deadline_at.map(|at| at + held);
        record.deadline_notice_at = record.deadline_notice_at.map(|at| at + held);
        assert!(stop_claimed(&record), "a limit hold moves both stamps");
        record.deadline_notice_at = None;
        assert!(!stop_claimed(&record), "a reopen clears the claim");
        record.deadline_notice_at = record.deadline_at.map(|at| at - held);
        assert!(!stop_claimed(&record), "a warn claim is not the stop");
    }

    #[test]
    fn a_hold_expires_after_its_window_unless_the_stop_or_the_kill_has_it() {
        let deadline = record().deadline_at.unwrap();
        let at = deadline - Duration::from_secs(600);
        let record = held(at);
        assert!(!interrupt_expired(&record, at + Duration::from_secs(59)));
        assert!(interrupt_expired(&record, at + INTERRUPT_WINDOW));

        let mut claimed = held(deadline + Duration::from_secs(1));
        claimed.deadline_notice_at = claimed.deadline_at;
        let after = deadline + Duration::from_secs(1) + INTERRUPT_WINDOW;
        assert!(!interrupt_expired(&claimed, after), "a claimed stop waits");
        claimed.deadline_notice_at = Some(deadline - Duration::from_secs(180));
        assert!(interrupt_expired(&claimed, after), "a warn claim does not");

        let late = held(deadline + Duration::from_secs(170));
        let kill = kill_at(&late).unwrap();
        assert!(!interrupt_expired(&late, kill + INTERRUPT_WINDOW));

        let mut unheld = held(at);
        unheld.interrupted_at = None;
        assert!(!interrupt_expired(&unheld, at + INTERRUPT_WINDOW));
        let mut settled = held(at);
        settled.status = RunStatus::Canceled;
        assert!(!interrupt_expired(&settled, at + INTERRUPT_WINDOW));
    }

    #[test]
    fn a_child_interrupt_marker_is_evidence_only_for_an_open_unheld_run() {
        let marker: Timestamp = "2026-01-01T00:10:00Z".parse().unwrap();
        let mut child = AgentState::stub("claude", "child", crate::agents::AgentStatus::Running);
        child.last_activity = marker - Duration::from_secs(5);
        let mut context = crate::agents::AgentContext::new("claude", marker);
        context.settle = Some(crate::agents::context::TurnSettle {
            at: marker,
            outcome: crate::agents::context::TurnSettleOutcome::Interrupted,
        });
        child.context = Some(context);
        let mut run = held(marker);
        run.interrupted_at = None;
        run.agent_id = Some(child.agent_id.clone());
        let agents = [child.clone()];
        assert_eq!(interrupt_evidence(&run, &agents), Some(marker));

        let mut stamped = run.clone();
        stamped.interrupted_at = Some(marker);
        assert_eq!(interrupt_evidence(&stamped, &agents), None);
        let mut reopened = run.clone();
        reopened.turn_opened_at = Some(marker);
        assert_eq!(interrupt_evidence(&reopened, &agents), None);
        let mut print = run.clone();
        print.subagent = false;
        assert_eq!(interrupt_evidence(&print, &agents), None);
        let mut other_kind = run.clone();
        other_kind.kind = AgentKind::new_unchecked("codex");
        assert_eq!(
            interrupt_evidence(&other_kind, &agents),
            None,
            "the card must be the run's own kind"
        );

        let mut active = child.clone();
        active.last_activity = marker;
        assert_eq!(
            interrupt_evidence(&run, &[active]),
            None,
            "work came after it"
        );
        let mut compacting = child.clone();
        compacting.soft_compact = Some(crate::agents::state::SoftCompactMark {
            continue_owed: Some(crate::agents::state::OwedContinue {
                message_id: crate::ids::MessageId::new(),
                queued_at: marker - Duration::from_secs(10),
                past_stop: true,
            }),
            ..Default::default()
        });
        assert_eq!(
            interrupt_evidence(&run, &[compacting]),
            None,
            "a stop RimZ sent for a compaction holds no run"
        );
        let mut other = child;
        other.agent_id = "other".into();
        assert_eq!(interrupt_evidence(&run, &[other]), None);
    }

    #[test]
    fn the_host_sends_the_stop_only_where_the_hook_has_not_claimed_it_in_time() {
        let mut record = record();
        let deadline = record.deadline_at.unwrap();
        let delay = Duration::from_secs(10);
        for kind in [
            "claude", "codex", "copilot", "droid", "grok", "opencode", "pi", "qwen",
        ] {
            record.kind = AgentKind::new_unchecked(kind);
            assert!(!stop_due_by_pane(&record, deadline), "{kind}");
            assert!(!stop_due_by_pane(
                &record,
                deadline + delay - Duration::from_secs(1)
            ));
            assert!(stop_due_by_pane(&record, deadline + delay), "{kind}");
            let mut claimed = record.clone();
            claimed.deadline_notice_at = claimed.deadline_at;
            assert!(!stop_due_by_pane(&claimed, deadline + delay), "{kind}");
        }
        record.kind = AgentKind::new_unchecked("claude");
        record.grace = Some(Duration::from_secs(12));
        assert!(!stop_due_by_pane(
            &record,
            deadline + Duration::from_secs(5)
        ));
        assert!(stop_due_by_pane(&record, deadline + Duration::from_secs(6)));
        record.grace = Some(Duration::from_secs(180));
        for kind in [
            "antigravity",
            "amp",
            "kimi",
            "kiro",
            "qoder",
            "unregistered",
        ] {
            record.kind = AgentKind::new_unchecked(kind);
            assert!(!stop_due_by_pane(
                &record,
                deadline - Duration::from_secs(1)
            ));
            assert!(stop_due_by_pane(&record, deadline), "{kind}");
        }
        record.grace = None;
        assert!(!stop_due_by_pane(&record, deadline));
    }
}
