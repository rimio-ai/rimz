//! Run lifecycle edges read from a workflow run's record before and after one publish.

use serde_json::{Map, Value, json};

use crate::harness::signal::Signal;
use crate::store::event::SignalSource;
use crate::store::workflow_run::{Ending, Hold, Record, Work};

/// The `workflow.*` signals one publish of a run fires: `workflow.ended` when it ends, with
/// `workflow.failed` beside it when it failed; `workflow.moved` when its newest open step changes
/// and it goes on; `workflow.waiting` when the room starts holding a step for a cause that needs
/// a fix. A loop task's own command run fires none, or a task on `workflow.ended` would fire
/// itself again at the end of each of its own runs.
pub fn run_signals(before: &Record, after: &Record) -> Vec<Signal> {
    if after.runs_task_command() {
        return Vec::new();
    }
    let mut names = Vec::new();
    let ended = after.ended.as_ref().filter(|_| before.ended.is_none());
    if after.ended.is_none() && newest_step(before) != newest_step(after) {
        names.push("workflow.moved");
    }
    if let Some(ended) = ended {
        names.push("workflow.ended");
        if matches!(ended.ending, Ending::Failed { .. }) {
            names.push("workflow.failed");
        }
    }
    if !needs_fix(before) && needs_fix(after) {
        names.push("workflow.waiting");
    }
    let mut base = Map::from_iter([
        ("run".to_owned(), json!(after.id)),
        ("workflow".to_owned(), json!(after.origin.label())),
        ("checkout".to_owned(), json!(after.checkout)),
    ]);
    if let Some(node) = newest_step(after) {
        base.insert("node".into(), json!(node));
    }
    names
        .into_iter()
        .map(|name| {
            let mut payload = base.clone();
            if name == "workflow.moved"
                && let Some(from) = newest_step(before)
            {
                payload.insert("from".into(), json!(from));
            }
            if ended.is_some() && name != "workflow.moved" {
                payload.insert("outcome".into(), json!(after.state()));
            }
            signal(name, payload)
        })
        .collect()
}

/// `step <n>` of the run's newest open step.
fn newest_step(record: &Record) -> Option<String> {
    record
        .open
        .keys()
        .next_back()
        .map(|number| format!("step {number}"))
}

/// Whether the room holds a step of the run for a cause that needs a fix.
fn needs_fix(record: &Record) -> bool {
    record.open.values().any(|step| {
        matches!(
            &step.work,
            Work::Held {
                hold: Hold::Room { kind: Some(kind), .. },
                ..
            } if kind.needs_fix()
        )
    })
}

fn signal(name: &str, payload: Map<String, Value>) -> Signal {
    Signal {
        // Only the four valid static signal names above reach this parser.
        name: name.parse().expect("static workflow signal name is valid"),
        payload,
        source: SignalSource::Lifecycle,
        watch: None,
    }
}

#[cfg(test)]
mod tests;
