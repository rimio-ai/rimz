use super::*;

fn workflow_wait(
    state: &StatePaths,
    suffix: u32,
    ended: bool,
    kind: Option<crate::ids::HoldKind>,
) -> PathBuf {
    use crate::store::workflow_run::{Ended, Ending, Hold, Record, Work};
    let id = crate::ids::WorkflowRunId::parse(&format!("wf_0190b8172c00700080000000{suffix:08}"))
        .unwrap();
    let at: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    let held = Work::Held {
        since: at,
        hold: Hold::Room {
            reason: "free disk low".to_owned(),
            kind,
            key: None,
        },
    };
    let record = Record {
        ended: ended.then_some(Ended {
            ending: Ending::Canceled,
            at,
            open: Vec::new(),
        }),
        ..Record::sample(id.clone(), std::path::Path::new("/repo")).with_step(1, "triage", held)
    };
    let paths = state.workflow_run(&id);
    std::fs::create_dir_all(&paths.home).unwrap();
    std::fs::write(&paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
    paths.record
}

#[test]
fn workflow_capacity_waits_fold_alike_on_producer_and_consumer_folds() {
    let (_dir, runtime, snapshot) = runtime();
    let state = StatePaths::under(runtime.workspace_id.clone(), &runtime.root).unwrap();
    let clocks: BTreeMap<_, _> = ["/repo/a", "/repo/b", "/repo/c"]
        .map(|checkout| {
            (
                serde_json::to_string(&("task", checkout)).unwrap(),
                serde_json::json!({"since": "2026-01-01T00:00:00Z", "fired": true}),
            )
        })
        .into();
    let when_path = runtime.lane_path("loop-when.json");
    std::fs::create_dir_all(when_path.parent().unwrap()).unwrap();
    std::fs::write(when_path, serde_json::to_vec(&clocks).unwrap()).unwrap();
    for (suffix, ended, kind) in [
        (1, false, Some(crate::ids::HoldKind::Disk)),
        (2, false, Some(crate::ids::HoldKind::Disk)),
        (3, false, Some(crate::ids::HoldKind::Capacity)),
        (4, false, None),
        (5, true, Some(crate::ids::HoldKind::Disk)),
    ] {
        workflow_wait(&state, suffix, ended, kind);
    }

    let mut actual = Vec::new();
    for opts in [cached_opts(), producing_opts()] {
        let projected = fold(snapshot.clone(), None, &runtime, opts);
        actual.push(serde_json::to_value(projected).unwrap()["throttle_notices"].clone());
    }
    let expected = serde_json::json!([
        {"kind": "disk", "reason": "free disk low", "count": 2}
    ]);
    assert_eq!(
        actual,
        [expected.clone(), expected],
        "count held runs; ignore self-clearing holds and ended runs"
    );
}

#[test]
fn removed_workflow_waits_clear() {
    let (_dir, runtime, snapshot) = runtime();
    let state = StatePaths::under(runtime.workspace_id.clone(), &runtime.root).unwrap();
    let record = workflow_wait(&state, 1, false, Some(crate::ids::HoldKind::Disk));
    let projected = fold_cached(snapshot, None, &runtime);
    let before = serde_json::to_value(&projected).unwrap()["throttle_notices"].clone();
    std::fs::remove_file(record).unwrap();
    let cleared = serde_json::to_value(fold_cached(projected, None, &runtime)).unwrap();
    assert_eq!(
        (before, cleared["throttle_notices"].clone()),
        (
            serde_json::json!([{"kind": "disk", "reason": "free disk low", "count": 1}]),
            serde_json::json!([])
        ),
        "a removed workflow wait leaves no stale summary"
    );
}

#[test]
fn self_clearing_and_legacy_holds_do_not_notify() {
    let (_dir, runtime, snapshot) = runtime();
    let state = StatePaths::under(runtime.workspace_id.clone(), &runtime.root).unwrap();
    for kind in [Some(crate::ids::HoldKind::Capacity), None] {
        let when = runtime.lane_path("loop-when.json");
        std::fs::create_dir_all(when.parent().unwrap()).unwrap();
        std::fs::write(
            when,
            br#"{"task":{"since":"2026-01-01T00:00:00Z","fired":true}}"#,
        )
        .unwrap();
        workflow_wait(&state, 1, false, kind);
        let projected = fold_cached(snapshot.clone(), None, &runtime);
        assert_eq!(
            serde_json::to_value(projected).unwrap()["throttle_notices"],
            serde_json::json!([])
        );
    }
}
