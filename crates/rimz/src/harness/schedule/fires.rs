//! A task's fires in its record: the open mark each fire writes for its checkout before it
//! launches, the launch proof of each firing checkout's newest scheduled launch, the summary of
//! the task's quiet fires (whose runs leave no history row and no home), and the one write that
//! settles a fire's outcome.
//!
//! Reads take no lock, since the clock pass reads the launch proof from the sidebar's import
//! graph.

use std::path::Path;

use jiff::Timestamp;

use super::catalog::TaskSource;
use super::run_log::{LoopRunRecord, LoopRunResult, QuietFires};
use super::strikes::{self, Signal};
use super::task_record::{self, Binding, FireMark, TaskRecord, TaskRecordErr};
use super::task_record_store::{self, TaskStoreErr};
use crate::ids::{FireId, MessageId, TaskId, WorkflowRunId};

pub(super) type Result<T> = std::result::Result<T, TaskStoreErr>;

fn checkout_key(checkout: Option<&Path>) -> String {
    checkout.map_or_else(String::new, |path| path.display().to_string())
}

/// Whether a scheduled launch of the task bound to `key` (a one-off retired at its fire
/// included) was stamped at or after `since`: by `checkout` when one is given, by any checkout
/// otherwise.
pub(super) fn scheduled_since(
    key: &str,
    checkout: Option<&Path>,
    since: Timestamp,
) -> std::result::Result<bool, TaskRecordErr> {
    let records = task_record::load()?;
    let Some((_, record)) = records.named(key) else {
        return Ok(false);
    };
    let stamps = &record.scheduled;
    Ok(match checkout {
        Some(_) => stamps
            .get(&checkout_key(checkout))
            .is_some_and(|at| *at >= since),
        None => stamps.values().any(|at| *at >= since),
    })
}

/// What a fire records about itself before it launches.
pub(super) struct Opening<'a> {
    pub(super) checkout: &'a Path,
    pub(super) booked_by: Vec<crate::agents::LaunchedBy>,
    /// Which of the fire's outcomes message its booker.
    pub(super) on: Option<crate::config::CheckOn>,
    pub(super) once: bool,
    pub(super) scope: crate::harness::schedule::task_record::ScopeKind,
    pub(super) at: Timestamp,
    pub(super) kind: crate::config::LaunchKind,
    pub(super) target: Option<String>,
    /// Whether the fire was made by hand, which the settle pass reads for a dead fire's row.
    pub(super) manual: bool,
}

/// Mint the fire's id on task `task`, the id the fire cached at its start (its record bound to
/// `binding` when it has none), and write its open mark for the checkout, in one write. Returns
/// the mark it displaced, which [`withdraw`] puts back for a fire that publishes no run.
pub(super) fn open(
    task: &TaskId,
    binding: &Binding,
    opening: Opening<'_>,
) -> Result<(FireId, Option<FireMark>)> {
    task_record_store::mutate(|records| {
        let record = records.bind_id(task, binding);
        let fire = FireId::new(task);
        let displaced = record.marks.insert(
            opening.checkout.to_owned(),
            FireMark {
                fire: fire.clone(),
                at: opening.at,
                booked_by: opening.booked_by,
                on: opening.on,
                report: None,
                once: opening.once,
                run: None,
                scope: opening.scope,
                result: None,
                kind: Some(opening.kind),
                target: opening.target,
                manual: opening.manual,
                opener: Some(super::task_record::ProcessMark::current()),
                child: None,
            },
        );
        (fire, displaced)
    })
}

/// Take back the open mark of a fire that published no run, restoring the mark it displaced;
/// a mark another fire has since written stays.
pub(super) fn withdraw(fire: &FireId, displaced: Option<FireMark>) -> Result<()> {
    task_record_store::mutate(|records| {
        let Some(record) = records.get_mut(&fire.task()) else {
            return;
        };
        let Some(checkout) = record
            .marks
            .iter()
            .find(|(_, mark)| &mark.fire == fire)
            .map(|(checkout, _)| checkout.clone())
        else {
            return;
        };
        match displaced {
            Some(mark) => record.marks.insert(checkout, mark),
            None => record.marks.remove(&checkout),
        };
    })
}

/// Write the launch child a fire spawned onto its mark, before the fire waits on it.
pub(super) fn spawned(fire: &FireId, pid: u32) -> Result<()> {
    task_record_store::mutate(|records| {
        if let Some(mark) = records
            .get_mut(&fire.task())
            .and_then(|record| mark_of(record, fire))
        {
            mark.child = Some(super::task_record::ProcessMark::of(pid));
        }
    })
}

/// Note the run a fire published, when it names one, and, for a scheduled fire, stamp the
/// task's launch proof.
pub(super) fn launched(
    fire: &FireId,
    run: Option<&WorkflowRunId>,
    scheduled: Option<(Option<&Path>, Timestamp)>,
) -> Result<()> {
    task_record_store::mutate(|records| {
        let Some(record) = records.get_mut(&fire.task()) else {
            return;
        };
        if let Some(mark) = mark_of(record, fire)
            && let Some(run) = run
        {
            mark.run = Some(run.clone());
        }
        let Some((checkout, at)) = scheduled else {
            return;
        };
        let stamp = record.scheduled.entry(checkout_key(checkout)).or_insert(at);
        if *stamp < at {
            *stamp = at;
        }
    })
}

fn mark_of<'a>(record: &'a mut TaskRecord, fire: &FireId) -> Option<&'a mut FireMark> {
    record.marks.values_mut().find(|mark| &mark.fire == fire)
}

/// A fire's outcome, settled in one write of its task's record.
pub(super) struct Outcome<'a> {
    pub(super) fire: &'a FireId,
    pub(super) result: LoopRunResult,
    pub(super) signal: Signal,
    /// The row a quiet fire leaves in the task's quiet summary instead of in history.
    pub(super) quiet: Option<LoopRunRecord>,
    /// A failure row ends the quiet streak; its count and last output stay.
    pub(super) ends_streak: bool,
    /// The strike threshold and the task's source, for a task that can strike out.
    pub(super) strike_out: Option<(u32, TaskSource)>,
    pub(super) now: Timestamp,
}

/// What a settled outcome did to the task's count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Settled {
    pub(super) count: u32,
    /// Whether this report moved the count: a fire's second report moves nothing.
    pub(super) counted: bool,
    pub(super) disabled: bool,
    /// Who the fire's outcome goes to, under the one message id every report of the fire
    /// carries, so a report retried after a failed write queues it once.
    pub(super) booker: Option<super::run_log::Booker>,
}

/// Move the strike count once per fire id, note the quiet summary, close the fire's mark and
/// disable a task that struck out, in one write. `None` when the task has no record.
pub(super) fn settle(outcome: Outcome<'_>) -> Result<Option<Settled>> {
    task_record_store::mutate(|records| {
        records
            .get_mut(&outcome.fire.task())
            .map(|record| settle_record(record, outcome))
    })
}

/// [`settle`] for an outcome judged from a mark read earlier without the lock: `None` when the
/// fire's mark is gone or closed since, as a fire that withdrew it reports its own outcome.
pub(super) fn settle_open(outcome: Outcome<'_>) -> Result<Option<Settled>> {
    task_record_store::mutate(|records| {
        let record = records.get_mut(&outcome.fire.task())?;
        mark_of(record, outcome.fire).filter(|mark| mark.result.is_none())?;
        Some(settle_record(record, outcome))
    })
}

fn settle_record(record: &mut TaskRecord, outcome: Outcome<'_>) -> Settled {
    let booker = mark_of(record, outcome.fire).and_then(|mark| {
        mark.result.get_or_insert(outcome.result);
        if mark.booked_by.is_empty() {
            return None;
        }
        let message = mark.report.get_or_insert_with(MessageId::new).clone();
        super::run_log::Booker::of(&mark.booked_by, mark.on, message)
    });
    let (count, counted) = strikes::apply(record, Some(outcome.fire), outcome.signal);
    if !counted {
        return Settled {
            count,
            counted,
            disabled: false,
            booker,
        };
    }
    if let Some(last) = outcome.quiet {
        note_quiet(&mut record.quiet, last);
    }
    if outcome.ends_streak
        && let Some(quiet) = record.quiet.as_mut()
    {
        quiet.streak = 0;
    }
    let disabled = outcome.signal == Signal::Strike
        && outcome.strike_out.is_some_and(|(max, source)| {
            count >= max
                && super::arming::disabled_if_live(
                    &mut record.arming,
                    source,
                    Some(count),
                    outcome.now,
                )
        });
    Settled {
        count,
        counted,
        disabled,
        booker,
    }
}

/// Count one more quiet fire, whose row `last` replaces the stored one unless that is newer: a
/// collection that lands late still counts.
fn note_quiet(quiet: &mut Option<QuietFires>, last: LoopRunRecord) {
    let (count, streak) = quiet
        .as_ref()
        .map_or((0, 0), |quiet| (quiet.count, quiet.streak));
    let last = match quiet.take() {
        Some(stored) if stored.last.at > last.at => stored.last,
        _ => last,
    };
    *quiet = Some(QuietFires {
        count: count.saturating_add(1),
        streak: streak.saturating_add(1),
        last,
    });
}

/// A failure row with no fire ends the task's quiet streak; a failed write leaves the streak to
/// the next one.
pub(super) fn reset_streak(binding: &Binding) -> Result<()> {
    let streaking = task_record::load()?
        .live(&binding.key())
        .and_then(|(_, record)| record.quiet.as_ref())
        .is_some_and(|quiet| quiet.streak != 0);
    if !streaking {
        return Ok(());
    }
    task_record_store::mutate(|records| {
        if let Some(quiet) = records
            .live_mut(&binding.key())
            .and_then(|record| record.quiet.as_mut())
        {
            quiet.streak = 0;
        }
    })
}

#[cfg(test)]
#[path = "fires/tests.rs"]
mod tests;
