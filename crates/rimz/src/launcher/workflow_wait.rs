//! Waiting on workflow runs and reading their asking state: poll one or more run ids every
//! 500 ms through a caller-supplied per-id reader, deadline, and interrupt probe, returning a
//! typed stop reason with the last pass's readings. Nothing here prints or exits; each caller
//! renders the outcome its own way.

use std::time::{Duration, Instant};

use crate::Store;
use crate::ids::WorkflowRunId;
use crate::store::workflow_run::Record;

const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Whether [`wait`] stops on the first ended run or only once every run has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitMode {
    /// Wait until every run has ended.
    All,
    /// Stop as soon as any run has ended (picking the first ended run in input id order).
    Any,
}

/// Where a workflow run stands at one read.
#[derive(Clone, Debug, PartialEq)]
pub enum RunReading {
    /// The run has ended (`record.ended` is set).
    Ended(Record),
    /// The run has not ended and open step `step` waits on the user.
    Asking { record: Record, step: u64 },
    /// The run has not ended and no open step waits on the user.
    Running(Record),
}

impl RunReading {
    /// The underlying run record, regardless of state.
    pub fn record(&self) -> &Record {
        match self {
            Self::Ended(record) | Self::Asking { record, .. } | Self::Running(record) => record,
        }
    }

    /// Consume the reading and return its run record.
    pub fn into_record(self) -> Record {
        match self {
            Self::Ended(record) | Self::Asking { record, .. } | Self::Running(record) => record,
        }
    }

    /// The first open step waiting on the user, when this run is asking.
    pub fn asking_step(&self) -> Option<u64> {
        match self {
            Self::Asking { step, .. } => Some(*step),
            Self::Ended(_) | Self::Running(_) => None,
        }
    }

    /// Whether the run has ended.
    fn is_ended(&self) -> bool {
        matches!(self, Self::Ended(_))
    }
}

/// Why [`wait`] stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitStop<I> {
    /// Every run ended (`selected` is `None` under [`WaitMode::All`]), or under [`WaitMode::Any`]
    /// the run at `selected` ended first in input id order.
    Ended { selected: Option<usize> },
    /// At least one run has an open step waiting on the user; `index` is the first such run in
    /// input id order and `step` is its first asking step.
    Asking { index: usize, step: u64 },
    /// The caller's interrupt probe returned `Some(...)` while runs were still going.
    Interrupted(I),
    /// The wait deadline passed while runs were still going.
    TimedOut,
}

/// Why [`wait`] stopped, together with the last pass's readings in input id order.
#[derive(Clone, Debug, PartialEq)]
pub struct WaitOutcome<I> {
    pub stop: WaitStop<I>,
    pub readings: Vec<RunReading>,
}

/// Read where `record` stands in `store`: ended, waiting on the user at a step, or still running.
pub fn read(store: Option<&Store>, record: Record) -> RunReading {
    if record.ended.is_some() {
        return RunReading::Ended(record);
    }
    match store.and_then(|store| super::workflow_start::waiting_on_user(store, &record)) {
        Some(step) => RunReading::Asking { record, step },
        None => RunReading::Running(record),
    }
}

/// Poll `ids` every 500 ms until a run waits on the user, runs end per `mode`, `interrupt`
/// answers, or `deadline` passes.
///
/// Stop precedence on each pass (after reading every id in `ids` order):
/// 1. Any run with an open step waiting on the user (first in `ids` order), even if another id
///    ended or `mode` is [`WaitMode::Any`].
/// 2. Under [`WaitMode::Any`], the first ended run in `ids` order.
/// 3. Under [`WaitMode::All`], every run ended.
/// 4. `interrupt()` returning `Some(...)` (not called when a run stopped the wait above).
/// 5. `deadline` reached (`Instant::now() >= deadline`).
///
/// Nothing is held locked across the 500 ms sleep between passes.
pub fn wait<I, E>(
    ids: &[WorkflowRunId],
    mode: WaitMode,
    deadline: Option<Instant>,
    mut read_one: impl FnMut(&WorkflowRunId) -> Result<RunReading, E>,
    mut interrupt: impl FnMut() -> Option<I>,
) -> Result<WaitOutcome<I>, E> {
    loop {
        let mut readings = Vec::with_capacity(ids.len());
        for id in ids {
            readings.push(read_one(id)?);
        }
        let stop = if let Some((index, step)) = readings
            .iter()
            .enumerate()
            .find_map(|(index, reading)| reading.asking_step().map(|step| (index, step)))
        {
            Some(WaitStop::Asking { index, step })
        } else if mode == WaitMode::Any
            && let Some(selected) = readings.iter().position(RunReading::is_ended)
        {
            Some(WaitStop::Ended {
                selected: Some(selected),
            })
        } else if readings.iter().all(RunReading::is_ended) {
            Some(WaitStop::Ended { selected: None })
        } else if let Some(payload) = interrupt() {
            Some(WaitStop::Interrupted(payload))
        } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            Some(WaitStop::TimedOut)
        } else {
            None
        };
        if let Some(stop) = stop {
            return Ok(WaitOutcome { stop, readings });
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests;
