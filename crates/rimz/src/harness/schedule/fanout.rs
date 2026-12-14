//! Read-only condition inspection for owned worktrees.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use jiff::Timestamp;

use super::task_record::{self, TaskRecords};
use super::{ParsedTrigger, Trigger, catalog::LoadedTask, fire};
use crate::RuntimePaths;
use crate::harness::when::{self, CiSource, Verdict, WindowReadings};

#[derive(Clone, Debug)]
pub struct CheckoutCondition {
    pub checkout: PathBuf,
    pub name: String,
    pub state: CheckoutState,
}

#[derive(Clone, Debug)]
pub enum CheckoutState {
    /// A fire holds the checkout but has published no run.
    Launched {
        at: Timestamp,
    },
    Workflow {
        run: crate::ids::WorkflowRunId,
        at: Timestamp,
    },
    Holding {
        since: Timestamp,
        hold: Duration,
        verdict: Verdict,
    },
    Ready {
        since: Timestamp,
        verdict: Verdict,
    },
    Fired {
        since: Option<Timestamp>,
        verdict: Verdict,
    },
    Waiting {
        verdict: Verdict,
    },
    Unknown {
        verdict: Verdict,
    },
}

pub fn inspect(
    name: &str,
    task: &LoadedTask,
    runtime: &RuntimePaths,
    records: &TaskRecords,
    ci_source: Option<&CiSource>,
    now: Timestamp,
) -> Result<Vec<CheckoutCondition>> {
    let Ok(ParsedTrigger {
        trigger: Trigger::Condition { expr, hold },
        ..
    }) = task.trigger()
    else {
        return Ok(Vec::new());
    };
    let entry = task.entry();
    let root = entry.resolved_root();
    let clocks = fire::last_when_states(runtime);
    let stamps = fire::last_stamps(runtime);
    let windows = WindowReadings::new(Some(runtime), now);
    let mut rows = Vec::new();
    for worktree in crate::worktree::discover_owned(&root)? {
        let checkout = crate::utils::path::normalize_path_lexical(&worktree.marker.worktree_path);
        let state = match records.launched(entry, &task.key(name), &checkout) {
            Some(launch) => match &launch.run {
                Some(run) => CheckoutState::Workflow {
                    run: run.clone(),
                    at: launch.at,
                },
                None => CheckoutState::Launched { at: launch.at },
            },
            None => {
                let verdict = when::evaluate(
                    expr,
                    &checkout,
                    ci_source,
                    entry.provider.as_ref(),
                    entry.account.as_ref(),
                    &windows,
                )
                .freshen(
                    expr,
                    &checkout,
                    ci_source,
                    fire::stamped(&stamps, records, task, name, Some(&checkout)).copied(),
                    Some(now),
                    true,
                );
                let raw_clock = fire::stamped(&clocks, records, task, name, Some(&checkout));
                let clock = raw_clock
                    .filter(|clock| clock.matches_condition(expr, *hold, &entry.run_dir()));
                let durable = records.live(&task.key(name)).and_then(|(_, record)| {
                    record
                        .condition_latches
                        .get(&task_record::checkout_key(Some(&checkout)))
                });
                let since = clock.map_or(now, |clock| clock.since);
                if verdict.truth == Some(false) {
                    CheckoutState::Waiting { verdict }
                } else if verdict.truth.is_none() {
                    CheckoutState::Unknown { verdict }
                } else if fire::condition_latched(expr, *hold, &entry.run_dir(), raw_clock, durable)
                {
                    CheckoutState::Fired {
                        since: clock.map(|clock| clock.since),
                        verdict,
                    }
                } else if let Some(hold) = hold
                    && u128::try_from(now.duration_since(since).as_millis()).unwrap_or(0)
                        < hold.as_millis()
                {
                    CheckoutState::Holding {
                        since,
                        hold: *hold,
                        verdict,
                    }
                } else {
                    CheckoutState::Ready { since, verdict }
                }
            }
        };
        rows.push(CheckoutCondition {
            checkout,
            name: worktree.marker.name,
            state,
        });
    }
    Ok(rows)
}
