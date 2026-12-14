use std::path::Path;

use super::*;
use crate::store::event::SignalSource;
use crate::store::workflow_run::{Ended, Origin};
use serde_json::{Value, json};

const ID: &str = "wf_0190b8172c0070008000000000000001";

/// A live run of `review` in `/repo/wt` whose open steps, by number, wait on `works`.
fn open(works: impl IntoIterator<Item = (u64, Work)>) -> Record {
    let mut record = Record::sample(ID.parse().unwrap(), Path::new("/repo/wt"));
    record.origin = Origin::Name("review".to_owned());
    works.into_iter().fold(record, |record, (number, work)| {
        record.with_step(number, "step", work)
    })
}

fn ended(mut record: Record, ending: Ending) -> Record {
    record.ended = Some(Ended {
        ending,
        at: record.created_at,
        open: record.open.keys().copied().collect(),
    });
    record
}

fn held(kind: crate::ids::HoldKind) -> Work {
    Work::Held {
        since: jiff::Timestamp::UNIX_EPOCH,
        hold: Hold::Room {
            reason: "held".to_owned(),
            kind: Some(kind),
            key: None,
        },
    }
}

fn names(signals: &[Signal]) -> Vec<&str> {
    signals.iter().map(|signal| signal.name.as_str()).collect()
}

#[test]
fn each_committed_edge_fires_its_signals_once() {
    use crate::ids::HoldKind;
    let first = || open([(1, Work::Watch)]);
    let failed = || Ending::Failed {
        reason: "boom".to_owned(),
        step: None,
        failure: None,
        launch_refused: false,
    };
    let cases: [(Record, Record, &[&str]); 10] = [
        (first(), open([(2, Work::Watch)]), &["workflow.moved"]),
        (
            first(),
            ended(first(), Ending::Done { result: json!(1) }),
            &["workflow.ended"],
        ),
        (
            first(),
            ended(first(), failed()),
            &["workflow.ended", "workflow.failed"],
        ),
        (
            first(),
            ended(first(), Ending::Canceled),
            &["workflow.ended"],
        ),
        (
            first(),
            open([(1, held(HoldKind::CheckFailed))]),
            &["workflow.waiting"],
        ),
        (
            first(),
            open([(2, held(HoldKind::Disk))]),
            &["workflow.moved", "workflow.waiting"],
        ),
        (first(), open([(1, held(HoldKind::Capacity))]), &[]),
        (open([(1, held(HoldKind::Store))]), first(), &[]),
        (ended(first(), failed()), ended(first(), failed()), &[]),
        (first(), first(), &[]),
    ];
    for (before, after, expected) in cases {
        let fired = run_signals(&before, &after);
        assert_eq!(names(&fired), expected, "{before:?} -> {after:?}");
        assert!(
            fired
                .iter()
                .all(|signal| signal.source == SignalSource::Lifecycle),
            "{fired:?}"
        );
    }
}

#[test]
fn a_loop_tasks_own_command_run_fires_nothing() {
    let command = || {
        let mut record = open([(1, Work::Due)]).task_started(
            "nightly",
            crate::ids::FireId::new(&crate::ids::TaskId::new()),
        );
        record.origin = Origin::Script("return 1".to_owned());
        record
    };
    let failed = Ending::Failed {
        reason: "exit 1".to_owned(),
        step: Some(1),
        failure: None,
        launch_refused: false,
    };
    assert!(
        run_signals(
            &command(),
            &ended(command(), Ending::Done { result: json!(0) })
        )
        .is_empty()
    );
    assert!(run_signals(&command(), &ended(command(), failed)).is_empty());
}

#[test]
fn a_signal_names_the_run_its_newest_step_and_its_checkout() {
    let payload = |signal: &Signal| Value::Object(signal.payload.clone());
    let moved = run_signals(&open([(1, Work::Watch)]), &open([(2, Work::Watch)]));
    assert_eq!(
        payload(&moved[0]),
        json!({
            "run": ID, "workflow": "review", "node": "step 2", "from": "step 1",
            "checkout": "/repo/wt"
        })
    );
    let failing = || open([(2, Work::Watch)]);
    let failure = Ending::Failed {
        reason: "boom".to_owned(),
        step: Some(2),
        failure: None,
        launch_refused: false,
    };
    for signal in &run_signals(&failing(), &ended(failing(), failure)) {
        assert_eq!(
            payload(signal),
            json!({
                "run": ID, "workflow": "review", "node": "step 2", "outcome": "failed",
                "checkout": "/repo/wt"
            })
        );
    }
}
