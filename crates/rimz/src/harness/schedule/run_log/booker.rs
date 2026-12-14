//! The message each fire owes the agent that booked its task, the booking chain's first link:
//! the fire's outcome, once, under the message id its fire mark keeps across reports, narrowed
//! by the row's `on`. The booker is found by launch id when the report lands, so a molted
//! booker gets it at its successor and one whose launch has ended is sent nothing. A send that
//! fails is warned and never retried, and moves no strike: the loop log holds the outcome
//! either way. A fire that launched its agent
//! or team sends nothing here: the launch's own report reaches the booker through
//! `harness::fleet::report_recipient`.

use std::path::PathBuf;

use super::{LoopRunRecord, LoopRunResult, RunPolarity};
use crate::agents::LaunchedBy;
use crate::config::CheckOn;
use crate::harness::signal::WatchVerdict;
use crate::ids::MessageId;
use crate::store::message::{DeliveryGate, HarnessNotice, MessageRecord, MessageSender};

/// Who a fire's outcome goes to, and which of its outcomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::harness::schedule) struct Booker {
    to: LaunchedBy,
    on: Option<CheckOn>,
    /// The id the outcome is queued under, the same on every report of one fire.
    message: MessageId,
}

impl Booker {
    pub(in crate::harness::schedule) fn of(
        booked_by: &[LaunchedBy],
        on: Option<CheckOn>,
        message: MessageId,
    ) -> Option<Self> {
        booked_by.first().map(|to| Self {
            to: to.clone(),
            on,
            message,
        })
    }

    fn wants(&self, polarity: RunPolarity) -> bool {
        match self.on {
            Some(CheckOn::Fail) => polarity == RunPolarity::Failure,
            Some(CheckOn::Success) => polarity == RunPolarity::Good,
            Some(CheckOn::Any) | None => true,
        }
    }
}

/// What a fire ran, which picks the wording of its outcome.
pub(super) enum Ran {
    /// A launch, or a fire that ended before its work started.
    Launch,
    /// A command, in the `shell` tool's wording.
    Command,
    /// A workflow run, in the starter report's words, which it holds.
    Workflow(String),
}

impl Ran {
    /// A shell task's command run is its command; any other run a fire started is a workflow's.
    pub(super) fn of(run: &crate::store::workflow_run::Record) -> Self {
        if run.runs_task_command() {
            Self::Command
        } else {
            Self::Workflow(report_text(run))
        }
    }
}

/// A fire's outcome owed to its booker, sent once the report's locks are down.
pub(in crate::harness) struct Owed {
    root: PathBuf,
    booker: Booker,
    record: LoopRunRecord,
    ran: Ran,
}

impl Owed {
    /// The outcome `record` of a fire in the room at `root`, when it is one `booker` wants. A
    /// delivery row's own message, and a row that is no outcome (a skip, a deferral), owe none,
    /// nor does a launch: the launched agent's or team's own report is the message
    /// (`harness::fleet::report_recipient`). A command or workflow run the fire started that is
    /// canceled, gives up on capacity, or fails a launch refusal is a failure here, as the starter
    /// report words it.
    pub(super) fn new(
        root: &std::path::Path,
        booker: Option<Booker>,
        record: &LoopRunRecord,
        ran: Ran,
    ) -> Option<Self> {
        let booker = booker?;
        let polarity = match (&ran, record.result) {
            (
                Ran::Command | Ran::Workflow(..),
                LoopRunResult::Canceled
                | LoopRunResult::ThrottleSkipped
                | LoopRunResult::LaunchRefused,
            ) => RunPolarity::Failure,
            _ => record.polarity()?,
        };
        let launched = record.result == LoopRunResult::Launched;
        (!launched && record.watch.is_none() && record.wakes.is_none() && booker.wants(polarity))
            .then(|| Self {
                root: root.to_path_buf(),
                booker,
                record: record.clone(),
                ran,
            })
    }
}

/// How a run ended, where it worked, and the command that shows it: the report its starter is
/// owed, and what its fire's booker is sent.
pub(crate) fn report_text(record: &crate::store::workflow_run::Record) -> String {
    use crate::store::workflow_run::{Ending, Origin};
    let name = match &record.origin {
        Origin::Name(name) => name.clone(),
        Origin::Path(path) => path.display().to_string(),
        Origin::Script(_) => "a script".to_owned(),
    };
    let ended = record.ended.as_ref().map(|ended| &ended.ending);
    let mut lines = vec![format!(
        "workflow run {} ({name}) ended {}",
        record.id,
        record.state()
    )];
    match ended {
        Some(Ending::Done { result }) if !result.is_null() => {
            lines.push(format!("result {result}"));
        }
        Some(Ending::Failed { reason, .. }) => lines.push(format!("reason {reason}")),
        _ => {}
    }
    let branch = crate::worktree::current_branch(&record.checkout)
        .map(|branch| format!(" on branch {branch}"))
        .unwrap_or_default();
    lines.push(format!("checkout {}{branch}", record.checkout.display()));
    let history = match ended {
        Some(Ending::Failed {
            step: Some(step), ..
        }) => format!("history: rimz workflow show {} {step}", record.id),
        _ => format!("history: rimz workflow show {}", record.id),
    };
    lines.push(history);
    lines.join("\n")
}

/// Queue `owed` for its booker's live row; a failure is warned, since nothing retries it.
pub(super) fn send(owed: Option<Owed>) {
    let Some(owed) = owed else {
        return;
    };
    let sent = crate::StatePaths::for_project_root(&owed.root)
        .map_err(anyhow::Error::from)
        .and_then(|state| {
            queue_notice(
                &state,
                &owed.booker.to,
                text(&owed.record, &owed.ran),
                HarnessNotice::Wait,
                &owed.booker.message,
            )
        });
    if let Err(error) = sent {
        tracing::warn!(task = owed.record.task, error = %format!("{error:#}"), "a fire's outcome not sent to its booker; the loop log holds it");
    }
}

/// Queue `text` as a harness `notice` for the live row of launch `to`, at its next turn
/// boundary; a launch that ended, or a room without a record, is told nothing.
fn queue_notice(
    state: &crate::StatePaths,
    to: &LaunchedBy,
    text: String,
    notice: HarnessNotice,
    message: &MessageId,
) -> anyhow::Result<()> {
    let runtime = crate::disk::paths::RuntimePaths::for_state(state)?;
    let Some(store) = crate::store::Store::open_existing(state.clone(), runtime) else {
        return Ok(());
    };
    let mut projection = store.runtime_projection(crate::store::runtime::RuntimeScope::Audit)?;
    crate::store::agent_context::attach_rest_certificates(
        store.runtime_paths(),
        projection.agents.iter_mut(),
    );
    let Some(agent) = crate::address::launch_row(&projection.agents, &to.kind, &to.agent_id)
        .filter(|agent| agent.ended_at.is_none())
    else {
        return Ok(());
    };
    let room = crate::workspace::record::read(&state.workspace_record)?;
    let mut record = MessageRecord::new(room.workspace_id, agent, text, DeliveryGate::Done)
        .with_channel(agent.lane_name())
        .with_sender(MessageSender::Harness { notice })
        .with_automated(true);
    record.message_id = message.clone();
    store.queue_message_once(&record, &room.session_name)?;
    Ok(())
}

/// The booking's id, then how the fire ended.
fn text(record: &LoopRunRecord, ran: &Ran) -> String {
    let booking = format!("schedule:{}", record.task);
    match ran {
        Ran::Workflow(report) => return format!("{booking}\n{report}"),
        Ran::Command => {
            if let Some(check) = &record.check {
                let elapsed_ms = check.duration_ms.or(record.duration_ms).unwrap_or(0);
                let verdict = if check.timed_out {
                    WatchVerdict::TimedOut { elapsed_ms }
                } else {
                    WatchVerdict::Exited {
                        code: check.code,
                        elapsed_ms,
                    }
                };
                let mut line = format!("{booking} · {}", verdict.label());
                if let Some(output) = &check.output_path {
                    line.push_str(&format!(" · output: {}", output.display()));
                }
                return line;
            }
        }
        Ran::Launch => {}
    }
    let mut head = format!("{booking} · {}", record.result.label());
    if let Some(target) = &record.target {
        head.push_str(&format!(" {target}"));
    }
    std::iter::once(head)
        .chain(record.error.clone())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::schedule::run_log::LoopRunMode;

    /// A run a fire started that is canceled or gives up on capacity reaches its booker, as a
    /// failure under `on`; a skip that started no work stays silent.
    #[test]
    fn a_canceled_or_given_up_run_reaches_its_booker_as_a_failure() {
        let to = LaunchedBy {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            agent_id: "booker".into(),
        };
        let owes = |on: Option<CheckOn>, result: LoopRunResult, ran: Ran| {
            let booker = Booker::of(std::slice::from_ref(&to), on, MessageId::new());
            let record = LoopRunRecord::new("nightly", result, LoopRunMode::Scheduled, 0);
            Owed::new(std::path::Path::new("/repo"), booker, &record, ran).is_some()
        };
        let workflow = || Ran::Workflow(String::new());
        for result in [
            LoopRunResult::Canceled,
            LoopRunResult::ThrottleSkipped,
            LoopRunResult::LaunchRefused,
        ] {
            for on in [None, Some(CheckOn::Fail)] {
                assert!(owes(on, result, Ran::Command), "{on:?} {result:?}");
                assert!(owes(on, result, workflow()), "{on:?} {result:?}");
            }
            assert!(
                !owes(Some(CheckOn::Success), result, workflow()),
                "{result:?}"
            );
            assert!(!owes(None, result, Ran::Launch), "{result:?}");
        }
    }

    #[test]
    fn report_text_names_the_failed_step_in_its_history_command() {
        use crate::ids::WorkflowRunId;
        use crate::store::workflow_run::{Ended, Ending, Record};
        use jiff::Timestamp;

        let id = WorkflowRunId::parse("wf_0190b8172c0070008000000000000001").unwrap();
        let make = |ending: Ending| {
            let mut record = Record::sample(id.clone(), std::path::Path::new("/tmp/repo"));
            record.ended = Some(Ended {
                ending,
                at: Timestamp::UNIX_EPOCH,
                open: Vec::new(),
            });
            report_text(&record)
        };
        let failed_step = make(Ending::Failed {
            reason: "the call ran past its timeout of 3h".into(),
            step: Some(3),
            failure: None,
            launch_refused: false,
        });
        let failed_no_step = make(Ending::Failed {
            reason: "the script threw".into(),
            step: None,
            failure: None,
            launch_refused: false,
        });
        let done = make(Ending::Done {
            result: serde_json::Value::Null,
        });
        assert_eq!(
            [
                failed_step.lines().last().unwrap(),
                failed_no_step.lines().last().unwrap(),
                done.lines().last().unwrap(),
            ],
            [
                "history: rimz workflow show wf_0190b8172c0070008000000000000001 3",
                "history: rimz workflow show wf_0190b8172c0070008000000000000001",
                "history: rimz workflow show wf_0190b8172c0070008000000000000001",
            ]
        );
    }
}
