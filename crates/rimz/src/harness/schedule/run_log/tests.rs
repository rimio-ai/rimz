use super::super::task_record::{Binding, FireMark, TaskRecord};
use super::*;
use crate::ids::{FireId, TaskId};
use crate::store::workflow_run::{Ended, Ending, Origin, Record, Starter};
use std::io::Write as _;

/// Runs test `name` again in a private home where each of `tasks` is a machine task bound
/// under its [`id`], since a view shows only the rows of a bound task: whether this is the
/// parent, done.
fn reexec_with_tasks(name: &str, tasks: &[&str]) -> bool {
    if super::super::test_homes::reexec_with_private_homes(name) {
        return true;
    }
    super::super::task_record_store::mutate(|records| {
        for task in tasks {
            let binding = Binding {
                scope: super::super::task_record::Scope::Machine,
                name: (*task).to_owned(),
            };
            records.tasks.insert(id(task), TaskRecord::new(binding));
        }
    })
    .unwrap();
    false
}

/// A fixed task id per name, so a row and the query that reads it agree.
fn id(name: &str) -> TaskId {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut hasher);
    TaskId::parse(&format!("task_{:032x}", u128::from(hasher.finish()))).unwrap()
}

#[test]
fn holder_survives_the_codec_and_caps_without_changing_legacy_records() {
    let legacy = serde_json::json!({
        "task": "busy", "at": "2026-01-01T00:25:00Z", "result": "overlapped"
    });
    let holder = serde_json::json!({"pid": 42424, "started_at": "2026-01-01T00:00:00Z"});
    let mut named = legacy.clone();
    named["holder"] = holder.clone();
    let mut locked = legacy.clone();
    locked["result"] = "completed".into();
    locked["run_lock"] = holder;
    let encoded: Vec<_> = [legacy.clone(), named.clone(), locked.clone()]
        .into_iter()
        .map(|value| {
            let record: LoopRunRecord = serde_json::from_value(value).unwrap();
            let bytes = serde_json::to_vec(&capped_record(&record)).unwrap();
            let decoded: LoopRunRecord = serde_json::from_slice(&bytes).unwrap();
            serde_json::to_value(decoded).unwrap()
        })
        .collect();
    assert_eq!(encoded, [legacy, named, locked]);
}

#[test]
fn workflow_skip_round_trips_as_a_neutral_result() {
    let value = serde_json::json!({"task":"review", "at":"2026-01-01T00:00:00Z", "result":"workflow_skipped", "run_id":"wf_existing"});
    let row = serde_json::from_value::<LoopRunRecord>(value.clone());
    assert!(row.is_ok(), "workflow skip is a persisted result: {row:?}");
    let row = row.unwrap();
    assert_eq!(row.result.label(), "skipped");
    assert_eq!(row.polarity(), None);
    assert_eq!(row.result.spawn_exit_code(), None);
    assert_eq!(
        serde_json::to_value(row).unwrap()["result"],
        value["result"]
    );
}

#[test]
fn stages_fold_legacy_judges_and_use_the_last_answer() {
    let legacy: LoopRunRecord = serde_json::from_value(serde_json::json!({
        "task": "guard", "at": "2026-01-01T00:00:00Z", "result": "check_skipped",
        "check": {"code": 0, "timed_out": false, "output": "old reason", "agent": {
            "profile": "haiku", "kind": "claude", "verdict": {"pass": true, "reason": "old reason"}
        }}
    }))
    .unwrap();
    let stages: Vec<_> = legacy.stages().collect();
    assert_eq!(
        stages.len(),
        1,
        "a legacy model check is one judge, not a shell stage"
    );
    assert!(
        matches!(&stages[0], RunStage::Judge(judge) if judge.reason.as_deref() == Some("old reason"))
    );
    assert_eq!(legacy.last_verdict(), Some(true));
    let row: LoopRunRecord = serde_json::from_value(serde_json::json!({
        "task": "guard", "at": "2026-01-01T00:00:00Z", "result": "check_skipped",
        "check": {"code": 1, "timed_out": false, "output": "shell failed"},
        "judge": [
            {"profile": "haiku", "kind": "claude", "verdict": true, "reason": "fixed"},
            {"profile": "sonnet", "kind": "claude", "error": "outage"}
        ]
    }))
    .unwrap();
    assert_eq!(row.stages().count(), 3);
    assert_eq!(
        row.last_verdict(),
        Some(true),
        "no answer does not replace the last verdict"
    );
    assert_eq!(row.polarity(), Some(RunPolarity::Good));
}

#[test]
fn every_judge_reason_and_error_is_capped() {
    let evidence = format!("{}tail", "界".repeat(CHECK_OUTPUT_CAP));
    let row: LoopRunRecord = serde_json::from_value(serde_json::json!({
        "task": "guard", "at": "2026-01-01T00:00:00Z", "result": "check_skipped",
        "judge": [
            {"profile": "haiku", "kind": "claude", "verdict": false, "reason": evidence, "error": evidence, "retry": evidence},
            {"profile": "sonnet", "kind": "claude", "reason": evidence, "error": evidence, "retry": evidence}
        ]
    })).unwrap();
    let capped = serde_json::to_value(capped_record(&row)).unwrap();
    assert_eq!(capped["judge"].as_array().map(Vec::len), Some(2));
    for judge in capped["judge"].as_array().unwrap() {
        for field in ["reason", "error", "retry"] {
            let text = judge[field].as_str().unwrap();
            assert!(
                text.len() <= CHECK_OUTPUT_CAP && text.ends_with("tail"),
                "{field}: {} bytes",
                text.len()
            );
        }
    }
}

#[test]
fn history_keeps_declines_and_refusals_and_counts_heard_since_acting() {
    use LoopRunResult::*;
    let mut rows = vec![record("task", 1, SignalSkipped)];
    for (index, result) in [
        Completed,
        CheckSkipped,
        CheckSkipped,
        BudgetSkipped,
        AccountSkipped,
        ThrottleSkipped,
        LaunchRefused,
        SurplusSkipped,
        Overlapped,
        TakeoverBlocked,
        TargetGone,
        Expired,
        Canceled,
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = record("task", index as i64 + 2, result);
        if result == CheckSkipped {
            row.check = Some(
                serde_json::from_value(serde_json::json!({
                    "code": if index == 1 { 0 } else { 1 }, "timed_out": false, "output": ""
                }))
                .unwrap(),
            );
        }
        rows.push(row);
    }
    let mut sibling = record("task", 20, SignalSkipped);
    sibling.signal = Some(SignalRecord {
        name: "ci.passed".parse().unwrap(),
        payload: Map::new(),
    });
    rows.extend([sibling.clone(), sibling.clone()]);
    let history = TaskHistory::split(rows, None);
    assert_eq!(history.fires.len(), 13);
    let heard = history.heard.unwrap();
    assert_eq!(heard.count, 2);
    assert_eq!(heard.since, Some(Timestamp::from_second(3).unwrap()));
    assert_eq!(heard.latest.as_str(), "ci.passed");
    let history = TaskHistory::split(vec![sibling.clone(), sibling], None);
    assert!(history.fires.is_empty());
    assert_eq!(history.heard.as_ref().unwrap().count, 2);
    assert_eq!(history.heard.unwrap().since, None);
}

#[test]
fn history_arming_cutoff_applies_to_fires_and_heard() {
    let rows = vec![
        record("wait", 1, LoopRunResult::Completed),
        record("wait", 2, LoopRunResult::SignalSkipped),
        record("wait", 3, LoopRunResult::Failed),
    ];
    let history = TaskHistory::split(rows, Some(Timestamp::from_second(3).unwrap()));
    assert_eq!(history.records.len(), 1);
    assert_eq!(history.fires.len(), 1);
    assert!(history.heard.is_none());
}

#[test]
fn stats_counts_fires_not_heard_siblings() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::stats_counts_fires_not_heard_siblings",
        &["wait"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    append_to(dir.path(), &record("wait", 10, LoopRunResult::Completed));
    append_to(
        dir.path(),
        &record("wait", 20, LoopRunResult::SignalSkipped),
    );
    let now = Timestamp::from_second(30)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let stats = stats(dir.path(), &now, None);
    assert_eq!(stats["wait"].runs, 1);
}

#[test]
fn agent_check_evidence_is_bounded_in_the_persisted_record() {
    let dir = tempfile::tempdir().unwrap();
    let evidence = format!("{}tail", "界".repeat(CHECK_OUTPUT_CAP));
    let mut row = record("guard", 1, LoopRunResult::CheckSkipped);
    row.check = Some(serde_json::from_value::<CheckRecord>(serde_json::json!({
        "code": 1, "timed_out": false, "output": evidence,
        "agent": {"profile": "haiku", "kind": "claude", "verdict": {"pass": false, "reason": evidence}, "error": evidence}
    })).unwrap());
    row.check
        .as_mut()
        .unwrap()
        .agent
        .as_mut()
        .unwrap()
        .verdict
        .as_mut()
        .unwrap()
        .reason = evidence.clone();
    append_to(dir.path(), &row);
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(log_path(dir.path())).unwrap()).unwrap();
    let check = &stored["check"];
    for text in [
        &check["output"],
        &check["agent"]["verdict"]["reason"],
        &check["agent"]["error"],
    ] {
        let text = text.as_str().unwrap();
        assert!(
            text.len() <= CHECK_OUTPUT_CAP && text.ends_with("tail"),
            "stored evidence must be a bounded UTF-8 tail: {} bytes",
            text.len()
        );
    }
}

#[test]
fn skipped_check_cost_counts_and_old_check_rows_still_parse() {
    let dir = tempfile::tempdir().unwrap();
    let mut row = record("guard", 1, LoopRunResult::CheckSkipped);
    row.cost_usd = Some(0.25);
    row.check =
        Some(serde_json::from_str(r#"{"code":0,"timed_out":false,"output":"old row"}"#).unwrap());
    assert!(row.check.as_ref().unwrap().agent.is_none());
    assert!(
        serde_json::to_value(&row.check)
            .unwrap()
            .get("agent")
            .is_none()
    );
    append_to(dir.path(), &row);
    let now = Timestamp::from_second(10)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    assert_eq!(
        spend_on_local_day(&task_records(dir.path(), &id("guard"), None), &now),
        0.25
    );
}

fn record(task: &str, second: i64, result: LoopRunResult) -> LoopRunRecord {
    LoopRunRecord {
        task_id: Some(id(task)),
        fire: None,
        kind: None,
        judge: Vec::new(),
        checkout: None,
        task: task.to_owned(),
        root: None,
        at: Timestamp::from_second(second).expect("timestamp"),
        result,
        mode: None,
        duration_ms: None,
        throttle_wait_ms: None,
        late_ms: None,
        holder: None,
        run_lock: None,
        absorbed: 0,
        error: None,
        check: None,
        watch: None,
        signal: None,
        condition: None,
        message_id: None,
        run_id: None,
        blocking_run: None,
        transcript_path: None,
        last_message: None,
        target: None,
        wakes: None,
        cost_usd: None,
        input_tokens: None,
        output_tokens: None,
        acted: None,
    }
}

/// Only a record whose fire consumed the row ends a self wait's arming: a gate or an overlap
/// that saw the exit leaves the row to fire again.
#[test]
fn only_a_consuming_terminal_record_ends_an_arming() {
    use LoopRunResult::*;
    let ends = |result, watch: Option<WatchVerdict>| {
        let mut record = record("shell-otter", 1, result);
        record.watch = watch;
        record.ends_arming()
    };
    let exited = || {
        Some(WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 10,
        })
    };
    let read: Vec<_> = [
        Delivered,
        Joined,
        CheckSkipped,
        TargetGone,
        BudgetSkipped,
        Overlapped,
        Errored,
    ]
    .into_iter()
    .map(|result| (result, ends(result, exited())))
    .chain([
        (
            Delivered,
            ends(Delivered, Some(WatchVerdict::NotMet { elapsed_ms: 10 })),
        ),
        (Delivered, ends(Delivered, None)),
    ])
    .collect();
    assert_eq!(
        read,
        [
            (Delivered, true),
            (Joined, true),
            (CheckSkipped, true),
            (TargetGone, true),
            (BudgetSkipped, false),
            (Overlapped, false),
            (Errored, false),
            (Delivered, false),
            (Delivered, false),
        ]
    );
    let mut canceled = record("shell-otter", 1, Canceled);
    assert!(!canceled.ends_arming(), "a stopped run ends no arming");
    canceled.wakes = Some(crate::config::TaskTarget {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        session: "launch-session".into(),
        handle: "@otter".into(),
    });
    assert!(canceled.ends_arming(), "a shell's cancel ends its arming");
}

#[test]
fn acting_polarity_preserves_show_membership() {
    use LoopRunResult::*;
    for (results, expected) in [
        (
            vec![Completed, Delivered, Joined, Launched],
            Some(RunPolarity::Good),
        ),
        (
            vec![
                Errored,
                StartFailed,
                Failed,
                VerifyFailed,
                TimedOut,
                BudgetExceeded,
            ],
            Some(RunPolarity::Failure),
        ),
        (
            vec![
                BudgetSkipped,
                SurplusSkipped,
                AccountSkipped,
                ThrottleSkipped,
                LaunchRefused,
                Canceled,
                TargetGone,
                CheckSkipped,
                SignalSkipped,
                Expired,
                Overlapped,
                TakeoverBlocked,
            ],
            None,
        ),
    ] {
        for result in results {
            assert_eq!(record("task", 1, result).polarity(), expected, "{result:?}");
        }
    }
    for (code, timed_out, expected) in [
        (Some(0), false, Some(RunPolarity::Good)),
        (Some(0), true, None),
        (Some(1), false, None),
        (None, true, None),
    ] {
        let mut row = record("task", 1, CheckSkipped);
        row.check = Some(CheckRecord {
            duration_ms: None,
            agent: None,
            code,
            timed_out,
            output: String::new(),
            output_path: None,
        });
        assert_eq!(row.polarity(), expected);
    }
}

#[test]
fn acting_and_heard_survive_skips_rotation_and_root_filtering() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::acting_and_heard_survive_skips_rotation_and_root_filtering",
        &["task", "only-heard"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let failed = record("task", 1, LoopRunResult::Failed);
    let completed = record("task", 2, LoopRunResult::Completed);
    crate::disk::rotating::append(&log_path(dir.path()), 1, &failed);
    crate::disk::rotating::append(&log_path(dir.path()), 1, &completed);
    let delivered = record("task", 3, LoopRunResult::Delivered);
    append_to(dir.path(), &delivered);
    let mut heard = record("task", 4, LoopRunResult::SignalSkipped);
    heard.signal = Some(SignalRecord {
        name: "ci.passed".parse().unwrap(),
        payload: Map::new(),
    });
    append_to(dir.path(), &heard);
    heard.at = Timestamp::from_second(5).unwrap();
    append_to(dir.path(), &heard);
    let mut legacy_skip = record("task", 6, LoopRunResult::SignalSkipped);
    append_to(dir.path(), &legacy_skip);
    legacy_skip.task = "only-heard".into();
    legacy_skip.task_id = Some(id("only-heard"));
    legacy_skip.signal = heard.signal.clone();
    append_to(dir.path(), &legacy_skip);
    let mut foreign = record("task", 7, LoopRunResult::Failed);
    foreign.root = Some(PathBuf::from("/other"));
    append_to(dir.path(), &foreign);
    let now = Timestamp::from_second(10)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let stats = stats(dir.path(), &now, Some(Path::new("/project")));
    let task = &stats["task"];
    assert_eq!(
        task.acting,
        Some(ActingRun {
            record: delivered,
            polarity: RunPolarity::Good,
            streak: 2,
            since: Some(failed.at),
            failed_at: Vec::new(),
        })
    );
    assert_eq!(
        task.heard,
        Some(HeardSignal {
            signal: "ci.passed".parse().unwrap(),
            at: heard.at
        })
    );
    assert_eq!(task.last.as_ref().unwrap().result, LoopRunResult::Delivered);
    assert_eq!(task.runs, 3);
    assert_eq!(
        task.acting,
        acting_run(&task_records(
            dir.path(),
            &id("task"),
            Some(Path::new("/project"))
        ))
    );
    assert!(stats["only-heard"].acting.is_none());
    assert!(stats["only-heard"].heard.is_some());
    assert_eq!(stats["only-heard"].runs, 0);
    assert!(stats["only-heard"].last.is_none());
}

#[test]
fn in_flight_rows_merge_into_the_logged_rows_by_time() {
    let launched = |second| record("task", second, LoopRunResult::Launched);
    let logged = vec![
        record("task", 10, LoopRunResult::Completed),
        record("task", 30, LoopRunResult::Overlapped),
    ];
    let merged = merge_by_at(logged, vec![launched(5), launched(10), launched(20)]);
    let order = merged
        .iter()
        .map(|row| (row.at.as_second(), row.result))
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            (5, LoopRunResult::Launched),
            (10, LoopRunResult::Completed),
            (10, LoopRunResult::Launched),
            (20, LoopRunResult::Launched),
            (30, LoopRunResult::Overlapped),
        ]
    );
}

#[test]
fn acting_streak_uses_log_order_and_resets_on_opposite_polarity() {
    let good = record("task", 30, LoopRunResult::Completed);
    let failed = record("task", 10, LoopRunResult::Failed);
    let error = record("task", 20, LoopRunResult::Errored);
    let neutral = record("task", 40, LoopRunResult::Canceled);
    assert_eq!(
        acting_run(&[
            good.clone(),
            failed.clone(),
            neutral.clone(),
            error.clone(),
            neutral
        ]),
        Some(ActingRun {
            record: error.clone(),
            polarity: RunPolarity::Failure,
            streak: 2,
            since: Some(good.at),
            failed_at: vec![failed.at, error.at],
        })
    );
    assert_eq!(acting_run(&[]), None);

    // A quiet fire between two failures ends the first one's streak, whatever the summary
    // stored: the failure after it reset the quiet streak.
    let quiet = QuietFires {
        count: 1,
        streak: 0,
        last: record("task", 15, LoopRunResult::Completed),
    };
    let after = with_quiet(acting_run(&[failed.clone(), error.clone()]), Some(&quiet)).unwrap();
    assert_eq!(
        (after.polarity, after.streak, after.since),
        (RunPolarity::Failure, 1, Some(quiet.last.at))
    );
    let older = QuietFires {
        last: record("task", 5, LoopRunResult::Completed),
        ..quiet
    };
    let after = with_quiet(acting_run(&[failed, error]), Some(&older)).unwrap();
    assert_eq!((after.streak, after.since), (2, None));
}

#[test]
fn start_failed_round_trips_and_has_no_spawn_exit_code() {
    let result = LoopRunResult::StartFailed;
    let encoded = serde_json::to_string(&result).expect("serialize result");
    assert_eq!(encoded, r#""start_failed""#);
    assert_eq!(
        serde_json::from_str::<LoopRunResult>(&encoded).expect("parse result"),
        result
    );
    assert_eq!(result.label(), "start failed");
    assert_eq!(result.spawn_exit_code(), None);
}

#[test]
fn scheduled_row_query_matches_task_root_mode_and_inclusive_time() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::run_log::tests::scheduled_row_query_matches_task_root_mode_and_inclusive_time",
    ) {
        return;
    }
    let root = Path::new("/project");
    let binding = Binding::for_task("task", super::super::catalog::TaskSource::Instance, root);
    super::super::task_record_store::mutate(|records| {
        records
            .tasks
            .insert(id("task"), TaskRecord::new(binding.clone()))
    })
    .unwrap();
    let since = Timestamp::from_second(10).expect("timestamp");
    for (task, recorded_root, second, mode, expected) in [
        ("task", root, 10, Some(LoopRunMode::Scheduled), true),
        ("task", root, 11, Some(LoopRunMode::Scheduled), true),
        ("task", root, 9, Some(LoopRunMode::Scheduled), false),
        ("other", root, 10, Some(LoopRunMode::Scheduled), false),
        (
            "task",
            Path::new("/other"),
            10,
            Some(LoopRunMode::Scheduled),
            false,
        ),
        ("task", root, 10, Some(LoopRunMode::Manual), false),
        ("task", root, 10, None, false),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(!has_scheduled_row_since(
            dir.path(),
            &binding.key(),
            root,
            None,
            since
        ));
        let mut row = record(task, second, LoopRunResult::Expired);
        row.root = Some(recorded_root.to_path_buf());
        row.mode = mode;
        append_to(dir.path(), &row);
        assert_eq!(
            has_scheduled_row_since(dir.path(), &binding.key(), root, None, since),
            expected,
            "{row:?}"
        );
    }
}

#[test]
fn append_then_stats_round_trips_records() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::append_then_stats_round_trips_records",
        &["wait"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");

    append_to(dir.path(), &record("wait", 10, LoopRunResult::Delivered));
    append_to(dir.path(), &record("wait", 12, LoopRunResult::TargetGone));

    let now = Timestamp::from_second(20)
        .expect("timestamp")
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let stats = stats(dir.path(), &now, None);
    let wait = stats.get("wait").expect("wait stats");
    assert_eq!(wait.runs, 2);
    assert_eq!(wait.acting.as_ref().unwrap().streak, 1);
    assert_eq!(
        wait.last.as_ref().unwrap().result,
        LoopRunResult::TargetGone
    );
}

#[test]
fn terminal_records_keep_durable_and_presentation_fields_separate() {
    for result in [
        LoopRunResult::Completed,
        LoopRunResult::Failed,
        LoopRunResult::VerifyFailed,
        LoopRunResult::TimedOut,
        LoopRunResult::BudgetSkipped,
        LoopRunResult::Overlapped,
        LoopRunResult::CheckSkipped,
        LoopRunResult::TargetGone,
        LoopRunResult::Expired,
        LoopRunResult::Errored,
        LoopRunResult::Canceled,
    ] {
        let record = LoopRunRecord::new("matrix", result, LoopRunMode::Scheduled, 17);
        assert_eq!(record.task, "matrix");
        assert_eq!(record.result, result);
        assert_eq!(record.mode, Some(LoopRunMode::Scheduled));
        assert_eq!(record.duration_ms, Some(17));
        assert_eq!(
            (
                record.error,
                record.check,
                record.run_id,
                record.transcript_path,
                record.last_message,
                record.target,
                record.cost_usd,
                record.input_tokens,
                record.output_tokens,
            ),
            (None, None, None, None, None, None, None, None, None)
        );
    }

    let check = CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(7),
        timed_out: false,
        output: "check output".to_owned(),
    };
    let mut record = LoopRunRecord::new("matrix", LoopRunResult::Failed, LoopRunMode::Manual, 19);
    record.error = Some("durable error".to_owned());
    record.check = Some(check.clone());
    record.run_id = Some("run_1".to_owned());
    record.transcript_path = Some("/tmp/transcript".to_owned());
    record.last_message = Some("last message".to_owned());
    record.target = Some("@coder".to_owned());
    record.cost_usd = Some(1.25);
    record.input_tokens = Some(10);
    record.output_tokens = Some(20);
    let presentation = LoopRunPresentation {
        failure_tail: Some("presentation tail".to_owned()),
        skip_reason: Some("presentation skip".to_owned()),
        streamed: true,
        exit_code: Some(7),
        ..LoopRunPresentation::default()
    };

    assert_eq!(record.error.as_deref(), Some("durable error"));
    assert_eq!(record.check, Some(check));
    assert_eq!(record.run_id.as_deref(), Some("run_1"));
    assert_eq!(record.transcript_path.as_deref(), Some("/tmp/transcript"));
    assert_eq!(record.last_message.as_deref(), Some("last message"));
    assert_eq!(record.target.as_deref(), Some("@coder"));
    assert_eq!(
        (record.cost_usd, record.input_tokens, record.output_tokens),
        (Some(1.25), Some(10), Some(20))
    );
    assert_eq!(
        presentation.failure_tail.as_deref(),
        Some("presentation tail")
    );
    assert_eq!(presentation.exit_code, Some(7));
    assert_eq!(
        presentation.skip_reason.as_deref(),
        Some("presentation skip")
    );
    assert!(presentation.streamed);
}

#[test]
fn verify_failed_keeps_its_distinct_label() {
    assert_eq!(LoopRunResult::VerifyFailed.label(), "verify failed");
}

#[test]
fn task_records_folds_log_generations() {
    let dir = tempfile::tempdir().expect("tempdir");
    let old = record("morning", 10, LoopRunResult::Completed);
    let new = record("other", 30, LoopRunResult::Completed);
    crate::disk::rotating::append(&log_path(dir.path()), 1, &old);
    crate::disk::rotating::append(&log_path(dir.path()), 1, &new);

    assert_eq!(task_records(dir.path(), &id("morning"), None), vec![old]);
    assert_eq!(task_records(dir.path(), &id("other"), None), vec![new]);
}

#[test]
fn daily_spend_uses_the_configured_local_day() {
    let now = "2026-06-02T00:30:00-04:00[America/New_York]"
        .parse::<ZonedDateTime>()
        .expect("zoned");
    let mut prior = record("wait", 0, LoopRunResult::Completed);
    prior.at = "2026-06-01T23:30:00Z".parse().expect("timestamp");
    prior.cost_usd = Some(3.0);
    let mut today = record("wait", 0, LoopRunResult::Completed);
    today.at = "2026-06-02T04:10:00Z".parse().expect("timestamp");
    today.cost_usd = Some(4.0);
    assert_eq!(spend_on_local_day(&[prior, today], &now), 4.0);
    let none = spend_on_local_day(&[], &now);
    assert!(none.is_sign_positive(), "{none}");
    assert_eq!(format!("${none:.2}"), "$0.00");
}

#[test]
fn cost_summary_uses_the_last_ten_costed_runs() {
    assert_eq!(cost_summary(&[]), TaskCostSummary::default());

    let mut records = vec![record("wait", 0, LoopRunResult::BudgetSkipped)];
    records[0].cost_usd = Some(f64::NAN);
    let mut first = record("wait", 1, LoopRunResult::Completed);
    first.cost_usd = Some(1.0);
    records.push(first);
    assert_eq!(cost_summary(&records).last_usd, Some(1.0));
    assert_eq!(cost_summary(&records).costed_runs, 1);

    for cost in 2..=12 {
        let mut costed = record("wait", cost, LoopRunResult::Completed);
        costed.cost_usd = Some(cost as f64);
        records.push(costed);
    }
    let summary = cost_summary(&records);
    assert_eq!(summary.last_usd, Some(12.0));
    assert_eq!(summary.avg_usd, Some(7.5));
    assert_eq!(summary.costed_runs, COST_WINDOW);
}

#[test]
fn stats_accumulates_only_same_local_day_spend() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::stats_accumulates_only_same_local_day_spend",
        &["wait"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let now = "2026-06-02T12:00:00-04:00[America/New_York]"
        .parse::<ZonedDateTime>()
        .expect("zoned");
    let path = dir.path().join("loop-runs.log.jsonl");
    std::fs::create_dir_all(path.parent().expect("log parent")).expect("log dir");
    let mut prior = record("wait", 0, LoopRunResult::Completed);
    prior.at = "2026-06-02T03:00:00Z".parse().expect("timestamp");
    prior.cost_usd = Some(3.0);
    let mut today = record("wait", 0, LoopRunResult::Completed);
    today.at = "2026-06-02T04:00:00Z".parse().expect("timestamp");
    today.cost_usd = Some(4.0);
    std::fs::write(
        path,
        format!(
            "{}\n{}\n",
            serde_json::to_string(&prior).expect("prior json"),
            serde_json::to_string(&today).expect("today json")
        ),
    )
    .expect("write run log");

    assert_eq!(stats(dir.path(), &now, None)["wait"].spend_today_usd, 4.0);
}

#[test]
fn held_stats_match_fresh_across_appends_rotation_and_roots() {
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new("/room");
    let other = Path::new("/other");
    let now = "2026-06-02T12:00:00Z[UTC]"
        .parse::<ZonedDateTime>()
        .unwrap();
    let mut held = HeldStats::new(dir.path());
    for (i, cap) in [u64::MAX, u64::MAX, 1, u64::MAX].into_iter().enumerate() {
        let mut row = record("task", i as i64, LoopRunResult::Completed);
        row.root = match i {
            0 => None,
            1 => Some(other.into()),
            _ => Some(root.into()),
        };
        crate::disk::rotating::append(&log_path(dir.path()), cap, &row);
        for filter in [root, other] {
            assert_eq!(
                held.stats(filter, &now),
                &stats(dir.path(), &now, Some(filter))
            );
        }
    }
}

#[test]
fn held_stats_reset_on_local_day_and_time_zone_change() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::held_stats_reset_on_local_day_and_time_zone_change",
        &["task"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new("/room");
    let mut row = record("task", 0, LoopRunResult::Completed);
    row.at = "2026-06-02T23:00:00Z".parse().unwrap();
    row.cost_usd = Some(3.0);
    append_to(dir.path(), &row);
    row.at = "2026-06-03T01:00:00Z".parse().unwrap();
    row.cost_usd = Some(4.0);
    append_to(dir.path(), &row);
    let mut held = HeldStats::new(dir.path());
    for (time, spend) in [
        ("2026-06-02T12:00:00Z[UTC]", 3.0),
        ("2026-06-03T12:00:00Z[UTC]", 4.0),
        ("2026-06-03T12:00:00+02:00[Europe/Berlin]", 7.0),
    ] {
        let now = time.parse::<ZonedDateTime>().unwrap();
        assert_eq!(
            held.stats(root, &now)
                .get("task")
                .map(|s| s.spend_today_usd),
            Some(spend)
        );
    }
}

#[test]
fn stats_folds_rotated_sibling_and_keeps_newest_last() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::stats_folds_rotated_sibling_and_keeps_newest_last",
        &["wait"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    crate::disk::rotating::append(
        &log_path(dir.path()),
        1,
        &record("wait", 20, LoopRunResult::Completed),
    );
    crate::disk::rotating::append(
        &log_path(dir.path()),
        1,
        &record("wait", 10, LoopRunResult::Failed),
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(log_path(dir.path()))
        .expect("open active")
        .write_all(b"not json\n")
        .expect("append malformed line");

    let now = Timestamp::from_second(30)
        .expect("timestamp")
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let stats = stats(dir.path(), &now, None);
    let wait = stats.get("wait").expect("wait stats");
    assert_eq!(wait.runs, 2);
    assert_eq!(wait.acting.as_ref().unwrap().streak, 1);
    assert_eq!(wait.last.as_ref().unwrap().result, LoopRunResult::Completed);
}

#[test]
fn stats_tracks_matching_result_streak_across_rotated_and_current_files() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::stats_tracks_matching_result_streak_across_rotated_and_current_files",
        &["wait"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    crate::disk::rotating::append(
        &log_path(dir.path()),
        1,
        &record("wait", 10, LoopRunResult::Failed),
    );
    crate::disk::rotating::append(
        &log_path(dir.path()),
        1,
        &record("wait", 20, LoopRunResult::Failed),
    );

    let now = Timestamp::from_second(30)
        .expect("timestamp")
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let stats = stats(dir.path(), &now, None);
    let wait = stats.get("wait").expect("wait stats");
    assert_eq!(wait.runs, 2);
    assert_eq!(wait.acting.as_ref().unwrap().streak, 2);
    assert_eq!(wait.last.as_ref().unwrap().result, LoopRunResult::Failed);
}

#[test]
fn new_fields_round_trip_and_task_records_filter() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut with_detail = record("wait", 10, LoopRunResult::Failed);
    with_detail.mode = Some(LoopRunMode::Manual);
    with_detail.duration_ms = Some(123);
    with_detail.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: Some(PathBuf::from("/tmp/wait.log")),
        code: Some(127),
        timed_out: false,
        output: "missing command".to_owned(),
    });
    with_detail.watch = Some(WatchVerdict::Exited {
        code: Some(127),
        elapsed_ms: 3_000,
    });
    with_detail.run_id = Some("run_0123456789abcdef0123456789abcdef".to_owned());
    with_detail.transcript_path = Some("/tmp/rimz/sessions/wait.jsonl".to_owned());
    with_detail.last_message = Some("last words".to_owned());
    with_detail.target = Some("@coder".to_owned());
    append_to(dir.path(), &with_detail);
    append_to(dir.path(), &record("other", 11, LoopRunResult::Completed));

    assert_eq!(
        task_records(dir.path(), &id("wait"), None),
        vec![with_detail]
    );
}

#[test]
fn throttle_vocabulary_is_durable_snake_case() {
    let mut held = record("wait", 0, LoopRunResult::ThrottleSkipped);
    held.throttle_wait_ms = Some(1_800_000);
    let encoded = serde_json::to_string(&held).unwrap();
    assert!(
        encoded.contains(r#""result":"throttle_skipped""#),
        "{encoded}"
    );
    assert!(
        encoded.contains(r#""throttle_wait_ms":1800000"#),
        "{encoded}"
    );
    assert_eq!(
        serde_json::from_str::<LoopRunRecord>(&encoded).unwrap(),
        held
    );
    assert_eq!(LoopRunResult::ThrottleSkipped.label(), "throttle skipped");
    assert_eq!(LoopRunResult::ThrottleSkipped.spawn_exit_code(), None);
    let capacity = serde_json::to_value(LoopRunResult::CapacityHeld).unwrap();
    assert_eq!(capacity, "capacity_held");
    assert_eq!(
        serde_json::from_value::<LoopRunResult>(capacity).unwrap(),
        LoopRunResult::CapacityHeld
    );
    assert_eq!(LoopRunResult::CapacityHeld.spawn_exit_code(), None);
    let refused = serde_json::to_value(LoopRunResult::LaunchRefused).unwrap();
    assert_eq!(refused, "launch_refused");
    assert_eq!(
        serde_json::from_value::<LoopRunResult>(refused).unwrap(),
        LoopRunResult::LaunchRefused
    );
    assert_eq!(LoopRunResult::LaunchRefused.label(), "launch refused");
    assert_eq!(LoopRunResult::LaunchRefused.spawn_exit_code(), None);
}

#[test]
fn late_ms_is_encoded_only_for_a_late_fire() {
    let mut late = record("wait", 0, LoopRunResult::Launched);
    assert!(
        !serde_json::to_string(&late).unwrap().contains("late_ms"),
        "on time"
    );
    late.late_ms = Some(183_600_000);
    let encoded = serde_json::to_string(&late).unwrap();
    assert!(encoded.contains(r#""late_ms":183600000"#), "{encoded}");
    assert_eq!(
        serde_json::from_str::<LoopRunRecord>(&encoded).unwrap(),
        late
    );
}

#[test]
fn old_minimal_records_still_parse() {
    let line = r#"{"task":"wait","at":"1970-01-01T00:00:10Z","result":"completed"}"#;
    let record: LoopRunRecord = serde_json::from_str(line).expect("legacy record");
    assert_eq!(record.task, "wait");
    assert_eq!(record.result, LoopRunResult::Completed);
    assert_eq!(record.mode, None);
    assert_eq!(record.check, None);
    assert_eq!(record.transcript_path, None);
    assert_eq!(record.watch, None);
    assert_eq!(record.throttle_wait_ms, None);
    assert!(!serde_json::to_string(&record).unwrap().contains("throttle"));
    // A fire of a task that cut a fresh tree each fire, before that went, named the tree.
    let line = r#"{"task":"night","at":"1970-01-01T00:00:10Z","result":"launched","worktree":{"path":"/repo-worktrees/night-19700101-000010","base_fallback":"origin unreachable"}}"#;
    let record: LoopRunRecord = serde_json::from_str(line).expect("fire tree record");
    assert_eq!(record.result, LoopRunResult::Launched);
    assert!(!serde_json::to_string(&record).unwrap().contains("worktree"));
    let line = r#"{"task":"wait","at":"1970-01-01T00:00:10Z","result":"completed","check":{"code":0,"timed_out":false,"output":"ok"}}"#;
    let record: LoopRunRecord = serde_json::from_str(line).expect("legacy check record");
    assert_eq!(record.watch, None);
    assert_eq!(record.check.as_ref().unwrap().output_path, None);
    let encoded = serde_json::to_string(&record).unwrap();
    assert_eq!(
        serde_json::from_str::<LoopRunRecord>(&encoded).unwrap(),
        record
    );
}

#[test]
fn append_caps_forensic_fields() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut record = record("wait", 10, LoopRunResult::Errored);
    record.error = Some("e".repeat(ERROR_CAP + 20));
    record.last_message = Some("m".repeat(LAST_MESSAGE_CAP + 20));
    record.check = Some(CheckRecord {
        duration_ms: None,
        agent: None,
        output_path: None,
        code: Some(1),
        timed_out: false,
        output: "o".repeat(CHECK_OUTPUT_CAP + 20),
    });
    record.signal = Some(SignalRecord {
        name: "ci.failed".parse().unwrap(),
        payload: Map::from_iter([(
            "detail".to_owned(),
            Value::String("s".repeat(CHECK_OUTPUT_CAP + 20)),
        )]),
    });

    append_to(dir.path(), &record);
    let stored = task_records(dir.path(), &id("wait"), None)
        .pop()
        .expect("stored record");
    assert_eq!(stored.error.expect("error").len(), ERROR_CAP);
    assert_eq!(stored.last_message.expect("last").len(), LAST_MESSAGE_CAP);
    assert_eq!(stored.check.expect("check").output.len(), CHECK_OUTPUT_CAP);
    assert!(
        stored
            .signal
            .expect("signal")
            .payload
            .contains_key("_truncated")
    );
}

#[test]
fn history_drops_named_launch_rows_and_keeps_each_runs_first_report() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::history_drops_named_launch_rows_and_keeps_each_runs_first_report",
        &["wf"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let run = |second, result, acted: Option<bool>| {
        let mut row = record("wf", second, result);
        row.run_id = Some("wf_1".to_owned());
        row.acted = acted;
        row.cost_usd = acted.map(|_| 2.0);
        row
    };
    let launch = run(1, LoopRunResult::Launched, None);
    let skipped = run(2, LoopRunResult::WorkflowSkipped, None);
    let report = run(3, LoopRunResult::Failed, Some(true));
    let again = run(4, LoopRunResult::Failed, Some(true));
    // An older binary logs the launch row after a fast run's report.
    let late = run(5, LoopRunResult::Launched, None);
    for row in [&launch, &skipped, &report, &again, &late] {
        append_to(dir.path(), row);
    }
    assert_eq!(
        task_records(dir.path(), &id("wf"), None),
        vec![skipped, report],
        "a launch row naming a run is dropped, early or late, a skip naming the run is kept, \
         and the run's first report wins"
    );
    let now = "2026-06-02T12:00:00Z[UTC]"
        .parse::<ZonedDateTime>()
        .unwrap();
    let stats = &stats(dir.path(), &now, None)["wf"];
    assert_eq!(stats.runs, 2, "the skip and the run's report are two fires");
    assert_eq!(stats.last.as_ref().map(|row| row.at.as_second()), Some(3));
    assert_eq!(
        stats.last.as_ref().map(|row| row.result),
        Some(LoopRunResult::Failed),
        "a launch row never stands in for the run's outcome"
    );
}

/// An ended run a fire of task `task` started in `checkout`, a minute long, with its report
/// owed: an installed workflow's run, which made `launches` launches.
fn ended_run(task: &str, fire: FireId, checkout: &Path, ending: Ending, launches: u32) -> Record {
    let mut run =
        Record::sample(crate::ids::WorkflowRunId::new(), checkout).task_started(task, fire);
    run.created_at = "2026-01-01T00:00:00Z".parse().unwrap();
    run.launches = launches;
    run.report = true;
    run.ended = Some(Ended {
        ending,
        at: "2026-01-01T00:01:00Z".parse().unwrap(),
        open: Vec::new(),
    });
    run
}

/// `run` as a shell task's command run.
fn command_run(mut run: Record) -> Record {
    run.origin = Origin::Script("return 0".to_owned());
    run
}

fn done() -> Ending {
    Ending::Done {
        result: serde_json::Value::Null,
    }
}

fn failed(reason: &str) -> Ending {
    Ending::Failed {
        reason: reason.to_owned(),
        step: Some(1),
        failure: None,
        launch_refused: false,
    }
}

#[test]
fn a_command_a_signal_killed_reports_its_check_with_its_output() {
    let root = tempfile::tempdir().unwrap();
    let state = crate::StatePaths::for_project_root(root.path()).unwrap();
    let log = root.path().join("output.log");
    std::fs::write(&log, "last words\n").unwrap();
    let reason = "the command was killed by signal 9";
    let ending = Ending::Failed {
        reason: reason.to_owned(),
        step: Some(1),
        failure: Some(serde_json::json!({"cause": "exit", "reason": reason, "output": log})),
        launch_refused: false,
    };
    let run = command_run(ended_run(
        "sh",
        FireId::new(&id("sh")),
        root.path(),
        ending,
        0,
    ));
    let check = command_exit(&state, &run).expect("a signal kill reports its check");
    assert_eq!(
        (check.code, check.timed_out, check.output_path),
        (None, false, Some(log))
    );
    assert!(check.output.contains("last words"), "{:?}", check.output);
}

#[test]
fn a_report_row_carries_the_facts_its_fire_sealed() {
    let mut launch = record("wf", 1, LoopRunResult::Launched);
    launch.absorbed = 2;
    launch.kind = Some(super::super::TaskKind::OneOff);
    launch.signal = Some(SignalRecord {
        name: "ci.failed".parse().unwrap(),
        payload: serde_json::Map::new(),
    });
    launch.run_lock = Some(RunLockInfo {
        pid: 7,
        started_at: Timestamp::from_second(1).unwrap(),
    });
    let sealed = fire_facts(&launch);
    let run = crate::ids::WorkflowRunId::new();
    let fire = FireId::new(&id("wf"));
    let facts = ReportFacts {
        task: "wf",
        fire: &fire,
        run: &run,
        manual: false,
        created_at: Timestamp::from_second(1).unwrap(),
        terminal_at: Timestamp::from_second(3).unwrap(),
        checkout: Path::new("/tree"),
        fire_facts: Some(&sealed),
    };
    let outcome = RunOutcome {
        result: LoopRunResult::Failed,
        acted: true,
        reason: None,
        quiet: false,
    };
    let row = report_row(&facts, &outcome);
    assert_eq!(row.result, LoopRunResult::Failed);
    assert_eq!(row.at.as_second(), 3);
    assert_eq!(row.run_id, Some(run.to_string()));
    assert_eq!((row.task_id, row.fire), (Some(id("wf")), Some(fire)));
    assert_eq!(
        (row.absorbed, row.kind, row.signal, row.run_lock),
        (launch.absorbed, launch.kind, launch.signal, launch.run_lock),
        "the report keeps the fire's own facts"
    );
}

/// A shell fire that placed its run in the row's tree keys its running row and its report row
/// at the checkout it sealed; a launched workflow run's report keys at its own checkout.
#[test]
fn one_fire_keys_its_running_and_report_rows_at_one_checkout() {
    let task = id("sh");
    let fire = FireId::new(&task);
    let mut launch = record("sh", 1, LoopRunResult::Launched);
    launch.checkout = Some("/project".into());
    let run = || {
        let mut run = ended_run("sh", fire.clone(), Path::new("/tree"), done(), 0);
        if let Starter::Task { facts, .. } = &mut run.starter {
            *facts = fire_facts(&launch);
        }
        run
    };
    let report = |run: &Record| {
        report_row(
            &ReportFacts::of(run, "sh").unwrap(),
            &RunOutcome::of(run).unwrap(),
        )
    };
    let command = command_run(run());
    let running = launch_row(&command, &fire, "sh".to_owned(), Path::new("/project"));
    assert_eq!(
        (running.checkout, report(&command).checkout),
        (Some("/project".into()), Some("/project".into()))
    );
    assert_eq!(report(&run()).checkout, Some("/tree".into()));
}

/// Mint a live record for the catalog task `name` under `root`, as `loop add` does: its
/// binding key and id.
fn bind(root: &Path, name: &str) -> (String, TaskId) {
    let catalog = super::super::catalog::TaskCatalog::load_lenient(Some(root));
    let binding = catalog.visible()[name].binding(name);
    let id =
        super::super::task_record_store::mutate(|records| records.mint(&binding, Timestamp::now()))
            .unwrap();
    (binding.key(), id)
}

fn quiet_of(key: &str) -> Option<QuietFires> {
    super::super::task_record::load()
        .unwrap()
        .live(key)
        .and_then(|(_, record)| record.quiet.clone())
}

#[test]
fn a_workflow_report_strikes_or_resets_once_per_run() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let state = crate::StatePaths::for_project_root(root.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    crate::Store::open(state.clone(), runtime)
        .unwrap()
        .record_workspace(&workspace)
        .unwrap();
    let entry = crate::config::TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        cron: Some("0 * * * *".into()),
        root: root.path().into(),
        ..crate::config::TaskEntry::default()
    };
    super::super::instances::insert(&state, "nightly", &entry).unwrap();
    let (key, nightly) = bind(root.path(), "nightly");
    let run = |ending: Ending, launches: u32| {
        ended_run(
            "nightly",
            FireId::new(&nightly),
            root.path(),
            ending,
            launches,
        )
    };
    let report = |run: &Record| report_run(&state, run, root.path(), &mut |_, _, _| {});
    let failed = run(failed("tests failed"), 1);
    for _ in 0..2 {
        report(&failed).unwrap();
        assert_eq!(
            super::super::strikes::load().unwrap().get(&key),
            Some(&1),
            "a re-reported run strikes once"
        );
    }
    let rows = task_records(&crate::disk::paths::logs_dir(), &nightly, Some(root.path()));
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(
        (
            row.result,
            row.run_id.as_deref(),
            row.error.as_deref(),
            row.acted,
            row.duration_ms
        ),
        (
            LoopRunResult::Failed,
            Some(failed.id.to_string().as_str()),
            Some("tests failed"),
            Some(true),
            Some(60_000)
        )
    );
    report(&run(done(), 0)).unwrap();
    assert_eq!(
        super::super::strikes::load().unwrap().get(&key),
        None,
        "a done run resets"
    );
    let rows = task_records(&crate::disk::paths::logs_dir(), &nightly, Some(root.path()));
    assert_eq!(rows.last().map(|row| row.acted), Some(Some(false)));
    report(&run(Ending::Canceled, 0)).unwrap();
    report(&failed).unwrap();
    assert_eq!(
        super::super::strikes::load().unwrap().get(&key),
        None,
        "cancel is neutral"
    );

    // A shell task's command run that ended done is quiet: collected again after a crash before
    // its delete, it counts once, with another task's quiet collection between the two.
    super::super::instances::insert(&state, "other", &entry).unwrap();
    let (other_key, other_id) = bind(root.path(), "other");
    let quiet = command_run(run(done(), 0));
    let other = command_run(ended_run(
        "other",
        FireId::new(&other_id),
        root.path(),
        done(),
        0,
    ));
    let logged = || task_records(&crate::disk::paths::logs_dir(), &nightly, Some(root.path()));
    let before = logged().len();
    for run in [&quiet, &other, &quiet] {
        assert!(matches!(report(run), Ok((Collected::Forgotten, _))));
    }
    let count = |key: &str| quiet_of(key).map(|q| q.count);
    assert_eq!((count(&key), count(&other_key)), (Some(1), Some(1)));
    assert_eq!(logged().len(), before, "a quiet run appends no row");
}

#[test]
fn a_run_that_gave_up_on_capacity_reports_a_neutral_throttle_skip() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let state = crate::StatePaths::for_project_root(root.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    crate::Store::open(state.clone(), runtime)
        .unwrap()
        .record_workspace(&workspace)
        .unwrap();
    let entry = crate::config::TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        cron: Some("0 * * * *".into()),
        root: root.path().into(),
        ..crate::config::TaskEntry::default()
    };
    super::super::instances::insert(&state, "nightly", &entry).unwrap();
    let (key, nightly) = bind(root.path(), "nightly");
    let reason = "the room held the launch past its give_up: 2 agents open";
    let gave_up = ended_run(
        "nightly",
        FireId::new(&nightly),
        root.path(),
        Ending::Failed {
            reason: reason.to_owned(),
            step: Some(1),
            failure: Some(serde_json::json!({"cause": "capacity", "reason": reason})),
            launch_refused: false,
        },
        0,
    );
    report_run(&state, &gave_up, root.path(), &mut |_, _, _| {}).unwrap();
    let rows = task_records(&crate::disk::paths::logs_dir(), &nightly, Some(root.path()));
    assert_eq!(
        rows.iter()
            .map(|row| (row.result, row.error.as_deref()))
            .collect::<Vec<_>>(),
        [(LoopRunResult::ThrottleSkipped, Some(reason))]
    );
    assert_eq!(
        super::super::strikes::load().unwrap().get(&key),
        None,
        "a capacity give-up never strikes"
    );
}

#[test]
fn a_run_whose_step_failed_launch_refusal_reports_neutral_launch_refused() {
    let root = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(root.path(), None).unwrap();
    let state = crate::StatePaths::for_project_root(root.path()).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    crate::Store::open(state.clone(), runtime)
        .unwrap()
        .record_workspace(&workspace)
        .unwrap();
    let entry = crate::config::TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        cron: Some("0 * * * *".into()),
        root: root.path().into(),
        ..crate::config::TaskEntry::default()
    };
    super::super::instances::insert(&state, "nightly", &entry).unwrap();
    let (key, nightly) = bind(root.path(), "nightly");
    let reason = "middleware gate.js rejected worker: off hours";
    let refused = ended_run(
        "nightly",
        FireId::new(&nightly),
        root.path(),
        Ending::Failed {
            reason: reason.to_owned(),
            step: Some(1),
            failure: Some(serde_json::json!({"cause": "invalid", "reason": reason})),
            launch_refused: true,
        },
        1,
    );
    report_run(&state, &refused, root.path(), &mut |_, _, _| {}).unwrap();
    let rows = task_records(&crate::disk::paths::logs_dir(), &nightly, Some(root.path()));
    assert_eq!(
        rows.iter()
            .map(|row| (row.result, row.error.as_deref()))
            .collect::<Vec<_>>(),
        [(LoopRunResult::LaunchRefused, Some(reason))]
    );
    assert_eq!(
        super::super::strikes::load().unwrap().get(&key),
        None,
        "a launch refusal never strikes"
    );
}

#[test]
fn only_a_done_run_keeps_its_checkout_held() {
    let root = tempfile::tempdir().unwrap();
    let state = crate::StatePaths::for_project_root(root.path()).unwrap();
    let binding = Binding::for_task(
        "resident",
        super::super::catalog::TaskSource::Instance,
        root.path(),
    );
    let task =
        super::super::task_record_store::mutate(|records| records.mint(&binding, Timestamp::now()))
            .unwrap();
    let checkout = root.path().join("checkout");
    std::fs::create_dir_all(&checkout).unwrap();
    for (ending, acted, kept) in [
        (done(), false, true),
        (failed("exit 1"), true, false),
        (failed("exit 1"), false, false),
        (Ending::Canceled, false, false),
        (done(), true, true),
        (Ending::Canceled, true, false),
    ] {
        let mark = FireMark::open(
            &task,
            crate::harness::schedule::task_record::ScopeKind::Worktree,
        );
        let label = format!("{ending:?} acted={acted}");
        let run = ended_run(
            "resident",
            mark.fire.clone(),
            &checkout,
            ending,
            u32::from(acted),
        );
        super::super::task_record_store::mutate(|records| {
            let record = records.get_mut(&task).unwrap();
            record.marks.insert(checkout.clone(), mark.clone());
        })
        .unwrap();
        report_run(&state, &run, root.path(), &mut |_, _, _| {}).unwrap();
        let records = super::super::task_record::load().unwrap();
        assert_eq!(
            records.get(&task).unwrap().marks[&checkout].holds_checkout(),
            kept,
            "{label}"
        );
    }
}

/// A dead agent fire that published a supervised run settles `launched` at once, naming no
/// run, whatever the run's state: the run's end is not the fire's outcome.
#[test]
fn a_dead_print_fire_settles_launched_without_waiting_on_its_run() {
    use crate::store::run::{RunRecord, RunStatus};
    let home = tempfile::tempdir().unwrap();
    let state = crate::StatePaths::for_project_root_under(home.path(), home.path()).unwrap();
    let task = TaskId::new();
    let mut mark = FireMark::open(
        &task,
        crate::harness::schedule::task_record::ScopeKind::Worktree,
    );
    mark.kind = Some(crate::config::LaunchKind::Agent);
    for status in [RunStatus::Running, RunStatus::Failed] {
        let mut run = RunRecord::new(
            crate::ids::WorkspaceId::from_project_root(home.path()),
            crate::ids::AgentKind::new_unchecked("codex"),
            crate::agents::PermissionMode::Auto,
            "task".into(),
            home.path().to_path_buf(),
        );
        run.loop_fire = Some(mark.fire.clone());
        run.status = status;
        crate::harness::run::create(&state, &run).unwrap();
        let row = dead_fire_row(&state, &mark.fire, "print", &mark, &mut |_, _, _| {})
            .unwrap()
            .expect("the fire settles now");
        assert_eq!(
            (row.result, row.run_id.as_deref()),
            (LoopRunResult::Launched, None),
            "{status:?}"
        );
    }
}

#[test]
fn report_run_notifies_once_on_strike_out_with_task_root_and_count() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&root, None).unwrap();
    let state = crate::StatePaths::for_project_root(&root).unwrap();
    let runtime = crate::RuntimePaths::for_state(&state).unwrap();
    crate::Store::open(state.clone(), runtime)
        .unwrap()
        .record_workspace(&workspace)
        .unwrap();
    let entry = crate::config::TaskEntry {
        args: vec!["false".to_owned()],
        timeout: Some("1m".to_owned()),
        cron: Some("0 * * * *".into()),
        max_strikes: Some(2),
        root: root.clone(),
        ..crate::config::TaskEntry::default()
    };
    super::super::instances::insert(&state, "nightly", &entry).unwrap();
    let (_, nightly) = bind(&root, "nightly");
    let mut notices = Vec::new();
    let report = |run: &Record, notices: &mut Vec<(String, PathBuf, u32)>| {
        report_run(&state, run, &root, &mut |task, path, count| {
            notices.push((task.to_owned(), path.to_path_buf(), count));
        })
        .unwrap()
    };
    let first = ended_run(
        "nightly",
        FireId::new(&nightly),
        &root,
        failed("first failure"),
        0,
    );
    let second = ended_run(
        "nightly",
        FireId::new(&nightly),
        &root,
        failed("second failure"),
        0,
    );
    let third = ended_run(
        "nightly",
        FireId::new(&nightly),
        &root,
        failed("third failure"),
        0,
    );

    report(&first, &mut notices);
    assert!(
        notices.is_empty(),
        "below threshold notifies nobody: {notices:?}"
    );

    report(&second, &mut notices);
    assert_eq!(notices, vec![("nightly".to_owned(), root.clone(), 2)]);

    // Replaying the striking run or reporting another failure once disabled fires no second notice.
    report(&second, &mut notices);
    report(&third, &mut notices);
    assert_eq!(notices.len(), 1, "{notices:?}");
}

#[test]
fn room_stats_tracks_late_floor_across_conclusive_runs_deliberate_skips_and_excludes_deferrals() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::room_stats_tracks_late_floor_across_conclusive_runs_deliberate_skips_and_excludes_deferrals",
        &["cron"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ts = |sec| Timestamp::from_second(sec).unwrap();
    let now = ts(1000).to_zoned_datetime(jiff::tz::TimeZone::UTC);
    append_to(dir.path(), &record("cron", 100, LoopRunResult::Completed));
    for (sec, result) in [
        (110, LoopRunResult::Deferred),
        (120, LoopRunResult::Overlapped),
        (130, LoopRunResult::SignalSkipped),
        (140, LoopRunResult::WorkflowSkipped),
        (150, LoopRunResult::CapacityHeld),
        (160, LoopRunResult::TakeoverBlocked),
    ] {
        append_to(dir.path(), &record("cron", sec, result));
    }
    let after_excluded = room_stats(dir.path(), &now, None);
    assert_eq!(after_excluded.rotated_floor, None);
    assert_eq!(after_excluded.tasks["cron"].last_floor, Some(ts(100)));

    for (sec, mode, result) in [
        (170, Some(LoopRunMode::Manual), LoopRunResult::CheckSkipped),
        (175, Some(LoopRunMode::Manual), LoopRunResult::BudgetSkipped),
        (
            180,
            Some(LoopRunMode::Manual),
            LoopRunResult::ThrottleSkipped,
        ),
        (185, Some(LoopRunMode::Manual), LoopRunResult::LaunchRefused),
        (190, None, LoopRunResult::CheckSkipped),
        (192, None, LoopRunResult::BudgetSkipped),
        (194, None, LoopRunResult::ThrottleSkipped),
        (196, None, LoopRunResult::LaunchRefused),
    ] {
        let mut row = record("cron", sec, result);
        row.mode = mode;
        append_to(dir.path(), &row);
    }
    let after_manual_skips = room_stats(dir.path(), &now, None);
    assert_eq!(
        after_manual_skips.tasks["cron"].last_floor,
        Some(ts(100)),
        "manual or untagged skips must not raise last_floor"
    );

    for (sec, mode, result) in [
        (
            200,
            Some(LoopRunMode::Scheduled),
            LoopRunResult::CheckSkipped,
        ),
        (
            210,
            Some(LoopRunMode::Scheduled),
            LoopRunResult::BudgetSkipped,
        ),
        (
            220,
            Some(LoopRunMode::Scheduled),
            LoopRunResult::ThrottleSkipped,
        ),
        (
            230,
            Some(LoopRunMode::Scheduled),
            LoopRunResult::LaunchRefused,
        ),
        (240, None, LoopRunResult::Canceled),
        (250, None, LoopRunResult::StartFailed),
        (260, None, LoopRunResult::Failed),
    ] {
        let mut row = record("cron", sec, result);
        row.mode = mode;
        append_to(dir.path(), &row);
        let got = room_stats(dir.path(), &now, None);
        assert_eq!(
            got.tasks["cron"].last_floor,
            Some(ts(sec)),
            "{result:?} must raise last_floor"
        );
    }

    super::super::task_record_store::mutate(|records| {
        let mut quiet = record("cron", 300, LoopRunResult::Completed);
        quiet.root = None;
        records.get_mut(&id("cron")).unwrap().quiet = Some(QuietFires {
            count: 1,
            streak: 1,
            last: quiet,
        });
    })
    .unwrap();
    let with_quiet = room_stats(dir.path(), &now, None);
    assert_eq!(with_quiet.tasks["cron"].last_floor, Some(ts(300)));
}

#[test]
fn room_stats_reports_rotated_floor_from_oldest_retained_record_across_rooms() {
    if reexec_with_tasks(
        "harness::schedule::run_log::tests::room_stats_reports_rotated_floor_from_oldest_retained_record_across_rooms",
        &["alpha", "beta"],
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ts = |sec| Timestamp::from_second(sec).unwrap();
    let now = ts(1000).to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let root_a = Path::new("/room-a");
    let root_b = Path::new("/room-b");
    let root_empty = Path::new("/room-empty");
    let active = log_path(dir.path());
    let rotated = crate::disk::rotating::rotated_path(&active);
    let mut row_old = record("beta", 400, LoopRunResult::Completed);
    row_old.root = Some(root_b.to_path_buf());
    let mut row_mid = record("beta", 350, LoopRunResult::Deferred);
    row_mid.root = Some(root_b.to_path_buf());
    let mut row_new = record("alpha", 500, LoopRunResult::Completed);
    row_new.root = Some(root_a.to_path_buf());
    std::fs::create_dir_all(active.parent().unwrap()).unwrap();
    {
        let mut file = std::fs::File::create(&rotated).unwrap();
        writeln!(file, "{}", serde_json::to_string(&row_old).unwrap()).unwrap();
        writeln!(file, "{}", serde_json::to_string(&row_mid).unwrap()).unwrap();
    }
    {
        let mut file = std::fs::File::create(&active).unwrap();
        writeln!(file, "{}", serde_json::to_string(&row_new).unwrap()).unwrap();
    }

    let mut held = HeldStats::new(dir.path());
    let for_a = held.room_stats(root_a, &now);
    assert_eq!(for_a.rotated_floor, Some(ts(350)));
    assert_eq!(for_a.tasks["alpha"].last_floor, Some(ts(500)));

    let for_empty = room_stats(dir.path(), &now, Some(root_empty));
    assert!(for_empty.tasks.is_empty());
    assert_eq!(for_empty.rotated_floor, Some(ts(350)));

    std::fs::remove_file(&rotated).unwrap();
    let unrotated = held.room_stats(root_a, &now);
    assert_eq!(unrotated.rotated_floor, None);
}
