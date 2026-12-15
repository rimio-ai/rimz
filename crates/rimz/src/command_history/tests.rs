use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Barrier, mpsc};
use std::time::{Duration, Instant};

use jiff::{Span, Timestamp};
use serde_json::json;

use super::*;
use crate::disk::atomic::testkit;
use crate::disk::paths;

fn ts(raw: &str) -> Timestamp {
    raw.parse().expect("valid test timestamp")
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

#[test]
fn normalize_argv_replaces_exact_target_word_and_has_target_slot_detects_it() {
    let raw = argv(&["agents", "logs", "@coder", "-n", "40"]);
    let normalized = normalize_argv(&raw, Some("@coder"));
    assert_eq!(
        normalized,
        argv(&["agents", "logs", "{target}", "-n", "40"])
    );

    let now = ts("2026-12-09T10:00:00Z");
    let slotted = CommandUse {
        argv: normalized,
        count: 1,
        first_used: now,
        last_used: now,
        current_score: 1.0,
    };
    assert!(slotted.has_target_slot());

    let plain = CommandUse {
        argv: argv(&["stats", "--window", "week"]),
        count: 1,
        first_used: now,
        last_used: now,
        current_score: 1.0,
    };
    assert!(!plain.has_target_slot());

    assert_eq!(normalize_argv(&raw, None), raw);
    assert_eq!(normalize_argv(&raw, Some("")), raw);
    assert_eq!(
        normalize_argv(
            &argv(&["agents", "logs", "@coder-2", "@coder"]),
            Some("@coder")
        ),
        argv(&["agents", "logs", "@coder-2", "{target}"])
    );
}

#[test]
fn missing_record_reads_empty_and_newer_corrupt_invalid_unreadable_refuse_reads_and_writes() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let record_path = paths::command_history_path_under(home.path());
    let history_dir = record_path.parent().unwrap();

    let empty = view_under(home.path(), now).unwrap();
    assert!(empty.is_empty());
    assert!(!record_path.exists());
    assert!(!history_dir.exists());

    for bad in [argv(&[]), argv(&[""]), argv(&["   ", "--flag"])] {
        let err = record_under(home.path(), &bad, None, now).unwrap_err();
        assert!(
            matches!(err, CommandHistoryErr::Invalid { .. }),
            "bad argv {bad:?}: {err:?}"
        );
        assert_eq!(err.path(), record_path.as_path());
    }
    assert!(!history_dir.exists());

    std::fs::create_dir_all(history_dir).unwrap();

    let newer_body = r#"{"version":2,"commands":[{"future":true}]}"#;
    std::fs::write(&record_path, newer_body).unwrap();
    let view_err = view_under(home.path(), now).unwrap_err();
    assert!(matches!(
        view_err,
        CommandHistoryErr::Newer {
            found: 2,
            supported: 1,
            ..
        }
    ));
    assert_eq!(view_err.path(), record_path.as_path());
    let record_err = record_under(home.path(), &argv(&["stats"]), None, now).unwrap_err();
    assert!(matches!(
        record_err,
        CommandHistoryErr::Newer {
            found: 2,
            supported: 1,
            ..
        }
    ));
    let forget_err = forget_under(home.path(), &argv(&["stats"])).unwrap_err();
    assert!(matches!(
        forget_err,
        CommandHistoryErr::Newer {
            found: 2,
            supported: 1,
            ..
        }
    ));
    assert_eq!(std::fs::read_to_string(&record_path).unwrap(), newer_body);

    let v0_body = r#"{"version":0,"commands":[]}"#;
    std::fs::write(&record_path, v0_body).unwrap();
    assert!(matches!(
        view_under(home.path(), now),
        Err(CommandHistoryErr::Invalid { .. })
    ));
    assert!(matches!(
        record_under(home.path(), &argv(&["stats"]), None, now),
        Err(CommandHistoryErr::Invalid { .. })
    ));
    assert!(matches!(
        forget_under(home.path(), &argv(&["stats"])),
        Err(CommandHistoryErr::Invalid { .. })
    ));
    assert_eq!(std::fs::read_to_string(&record_path).unwrap(), v0_body);

    let corrupt_body = "{broken json";
    std::fs::write(&record_path, corrupt_body).unwrap();
    let decode_err = view_under(home.path(), now).unwrap_err();
    assert!(matches!(decode_err, CommandHistoryErr::Decode { .. }));
    assert_eq!(decode_err.path(), record_path.as_path());
    assert!(matches!(
        record_under(home.path(), &argv(&["stats"]), None, now),
        Err(CommandHistoryErr::Decode { .. })
    ));
    assert!(matches!(
        forget_under(home.path(), &argv(&["stats"])),
        Err(CommandHistoryErr::Decode { .. })
    ));
    assert_eq!(std::fs::read_to_string(&record_path).unwrap(), corrupt_body);

    for invalid_payload in [
        json!({
            "version": 1,
            "commands": [{
                "argv": [],
                "count": 1,
                "first_used": "2026-12-09T10:00:00Z",
                "last_used": "2026-12-09T10:00:00Z",
                "score": 1.0,
                "score_at": "2026-12-09T10:00:00Z"
            }]
        }),
        json!({
            "version": 1,
            "commands": [{
                "argv": ["   ", "--flag"],
                "count": 1,
                "first_used": "2026-12-09T10:00:00Z",
                "last_used": "2026-12-09T10:00:00Z",
                "score": 1.0,
                "score_at": "2026-12-09T10:00:00Z"
            }]
        }),
        json!({
            "version": 1,
            "commands": [{
                "argv": ["stats"],
                "count": 1,
                "first_used": "2026-12-09T10:00:00Z",
                "last_used": "2026-12-09T10:00:00Z",
                "score": -1.0,
                "score_at": "2026-12-09T10:00:00Z"
            }]
        }),
        json!({
            "version": 1,
            "commands": [
                {
                    "argv": ["stats"],
                    "count": 1,
                    "first_used": "2026-12-09T10:00:00Z",
                    "last_used": "2026-12-09T10:00:00Z",
                    "score": 1.0,
                    "score_at": "2026-12-09T10:00:00Z"
                },
                {
                    "argv": ["stats"],
                    "count": 2,
                    "first_used": "2026-12-09T10:00:00Z",
                    "last_used": "2026-12-09T10:00:00Z",
                    "score": 2.0,
                    "score_at": "2026-12-09T10:00:00Z"
                }
            ]
        }),
    ] {
        let raw = serde_json::to_string(&invalid_payload).unwrap();
        std::fs::write(&record_path, &raw).unwrap();
        assert!(matches!(
            view_under(home.path(), now),
            Err(CommandHistoryErr::Invalid { .. })
        ));
        assert!(matches!(
            record_under(home.path(), &argv(&["doctor"]), None, now),
            Err(CommandHistoryErr::Invalid { .. })
        ));
        assert!(matches!(
            forget_under(home.path(), &argv(&["stats"])),
            Err(CommandHistoryErr::Invalid { .. })
        ));
        assert_eq!(std::fs::read_to_string(&record_path).unwrap(), raw);
    }

    std::fs::remove_file(&record_path).unwrap();
    std::fs::create_dir(&record_path).unwrap();
    let read_err = view_under(home.path(), now).unwrap_err();
    assert!(matches!(read_err, CommandHistoryErr::Read { .. }));
    assert_eq!(read_err.path(), record_path.as_path());
    assert!(matches!(
        record_under(home.path(), &argv(&["stats"]), None, now),
        Err(CommandHistoryErr::Read { .. })
    ));
    assert!(matches!(
        forget_under(home.path(), &argv(&["stats"])),
        Err(CommandHistoryErr::Read { .. })
    ));

    let blocked_home = tempfile::tempdir().unwrap();
    let blocked_dir = paths::command_history_path_under(blocked_home.path())
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::write(&blocked_dir, b"not a directory").unwrap();
    let write_err = record_under(blocked_home.path(), &argv(&["stats"]), None, now).unwrap_err();
    assert!(matches!(write_err, CommandHistoryErr::Write { .. }));
    assert_eq!(write_err.path(), blocked_dir.as_path());
    assert!(matches!(
        view_under(blocked_home.path(), now),
        Err(CommandHistoryErr::Read { .. })
    ));
    assert!(matches!(
        forget_under(blocked_home.path(), &argv(&["stats"])),
        Err(CommandHistoryErr::Read { .. })
    ));
}

#[test]
fn record_persists_v1_json_shape_normalizes_target_and_syncs_new_dir() {
    let home = tempfile::tempdir().unwrap();
    let t1 = ts("2026-11-02T09:14:00Z");
    let t2 = ts("2026-12-09T10:02:00Z");

    let fsyncs_before_first = testkit::fsync_count();
    record_under(
        home.path(),
        &argv(&["agents", "logs", "@coder", "-n", "40"]),
        Some("@coder"),
        t1,
    )
    .unwrap();
    let first_fsyncs = testkit::fsync_count() - fsyncs_before_first;
    assert_eq!(
        first_fsyncs, 3,
        "first create must fsync home for command-history dir, temp file, and command-history dir"
    );

    let record_path = paths::command_history_path_under(home.path());
    let history_dir = record_path.parent().unwrap();
    assert_eq!(
        std::fs::metadata(history_dir).unwrap().permissions().mode() & 0o7777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&record_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let fsyncs_before_second = testkit::fsync_count();
    record_under(
        home.path(),
        &argv(&["agents", "logs", "@reviewer", "-n", "40"]),
        Some("@reviewer"),
        t2,
    )
    .unwrap();
    let second_fsyncs = testkit::fsync_count() - fsyncs_before_second;
    assert_eq!(
        second_fsyncs, 2,
        "subsequent write must fsync temp file and command-history dir only"
    );

    let raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    let root_keys: BTreeSet<&str> = raw
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(root_keys, BTreeSet::from(["commands", "version"]));
    assert_eq!(raw["version"], 1);

    let rows = raw["commands"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let row = rows[0].as_object().unwrap();
    let row_keys: BTreeSet<&str> = row.keys().map(String::as_str).collect();
    assert_eq!(
        row_keys,
        BTreeSet::from([
            "argv",
            "count",
            "first_used",
            "last_used",
            "score",
            "score_at",
        ])
    );
    assert_eq!(
        row["argv"],
        json!(["agents", "logs", "{target}", "-n", "40"])
    );
    assert_eq!(row["count"], 2);
    assert_eq!(row["first_used"], "2026-11-02T09:14:00Z");
    assert_eq!(row["last_used"], "2026-12-09T10:02:00Z");
    assert_eq!(row["score_at"], "2026-12-09T10:02:00Z");

    record_under(home.path(), &argv(&["notes", "add", ""]), None, t2).unwrap();
    let uses = view_under(home.path(), t2).unwrap();
    assert_eq!(uses.len(), 2);
    let slotted = uses
        .iter()
        .find(|entry| entry.argv == argv(&["agents", "logs", "{target}", "-n", "40"]))
        .unwrap();
    assert!(slotted.has_target_slot());
    assert_eq!(slotted.count, 2);
    assert_eq!(slotted.first_used, t1);
    assert_eq!(slotted.last_used, t2);
    assert!(
        uses.iter()
            .any(|entry| entry.argv == argv(&["notes", "add", ""]))
    );
}

#[test]
fn frecency_decays_with_seven_day_half_life_and_handles_backward_clock_skew() {
    let home = tempfile::tempdir().unwrap();
    let day0 = ts("2026-11-01T00:00:00Z");
    let day7 = ts("2026-11-08T00:00:00Z");
    let day14 = ts("2026-11-15T00:00:00Z");
    let cmd = argv(&["stats", "--window", "week"]);

    record_under(home.path(), &cmd, None, day0).unwrap();
    let v0 = view_under(home.path(), day0).unwrap();
    assert!((v0[0].current_score - 1.0).abs() < 1e-12);

    let v7 = view_under(home.path(), day7).unwrap();
    assert!((v7[0].current_score - 0.5).abs() < 1e-12);

    record_under(home.path(), &cmd, None, day7).unwrap();
    let v7_after = view_under(home.path(), day7).unwrap();
    assert_eq!(v7_after[0].count, 2);
    assert_eq!(v7_after[0].first_used, day0);
    assert_eq!(v7_after[0].last_used, day7);
    assert!((v7_after[0].current_score - 1.5).abs() < 1e-12);

    let v14 = view_under(home.path(), day14).unwrap();
    assert!((v14[0].current_score - 0.75).abs() < 1e-12);

    let earlier = ts("2026-11-07T00:00:00Z");
    let v_skew = view_under(home.path(), earlier).unwrap();
    assert!((v_skew[0].current_score - 1.5).abs() < 1e-12);

    let skew_home = tempfile::tempdir().unwrap();
    let t = ts("2026-11-15T00:00:00Z");
    let t_minus_14d = ts("2026-11-01T00:00:00Z");
    let t_plus_7d = ts("2026-11-22T00:00:00Z");
    for _ in 0..4 {
        record_under(skew_home.path(), &cmd, None, t).unwrap();
    }
    record_under(skew_home.path(), &cmd, None, t_minus_14d).unwrap();

    let at_t = view_under(skew_home.path(), t).unwrap();
    assert!((at_t[0].current_score - 4.25).abs() < 1e-12);
    assert_eq!(at_t[0].count, 5);
    assert_eq!(at_t[0].first_used, t_minus_14d);
    assert_eq!(at_t[0].last_used, t);

    let at_plus_7d = view_under(skew_home.path(), t_plus_7d).unwrap();
    assert!((at_plus_7d[0].current_score - 2.125).abs() < 1e-12);

    let raw: serde_json::Value = serde_json::from_slice(
        &std::fs::read(paths::command_history_path_under(skew_home.path())).unwrap(),
    )
    .unwrap();
    assert_eq!(raw["commands"][0]["score_at"], "2026-11-15T00:00:00Z");
}

#[test]
fn view_ranks_by_score_then_last_used_then_count_then_argv() {
    let home = tempfile::tempdir().unwrap();
    let t0 = ts("2026-10-01T00:00:00Z");
    let t7 = ts("2026-10-08T00:00:00Z");
    let t14 = ts("2026-10-15T00:00:00Z");
    let path = paths::command_history_path_under(home.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({
            "version": 1,
            "commands": [
                {
                    "argv": ["zeta"],
                    "count": 3,
                    "first_used": t7,
                    "last_used": t7,
                    "score": 1.0,
                    "score_at": t7
                },
                {
                    "argv": ["alpha"],
                    "count": 3,
                    "first_used": t7,
                    "last_used": t7,
                    "score": 1.0,
                    "score_at": t7
                },
                {
                    "argv": ["higher-count"],
                    "count": 5,
                    "first_used": t7,
                    "last_used": t7,
                    "score": 1.0,
                    "score_at": t7
                },
                {
                    "argv": ["older-tie"],
                    "count": 9,
                    "first_used": t0,
                    "last_used": t0,
                    "score": 2.0,
                    "score_at": t0
                },
                {
                    "argv": ["top"],
                    "count": 1,
                    "first_used": t14,
                    "last_used": t14,
                    "score": 1.0,
                    "score_at": t14
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let ranked = view_under(home.path(), t14).unwrap();
    let order: Vec<&[String]> = ranked.iter().map(|entry| entry.argv.as_slice()).collect();
    assert_eq!(
        order,
        vec![
            argv(&["top"]).as_slice(),
            argv(&["higher-count"]).as_slice(),
            argv(&["alpha"]).as_slice(),
            argv(&["zeta"]).as_slice(),
            argv(&["older-tie"]).as_slice(),
        ]
    );
}

#[test]
fn cap_200_evicts_lowest_current_score_ties_oldest_last_used_count_reverse_argv_never_just_recorded()
 {
    let home = tempfile::tempdir().unwrap();
    let base = ts("2026-10-01T00:00:00Z");

    record_under(home.path(), &argv(&["cmd-000"]), None, base).unwrap();
    let t_one_hour = base.checked_add(Span::new().hours(1)).unwrap();
    record_under(home.path(), &argv(&["cmd-001"]), None, t_one_hour).unwrap();
    let t_day = base.checked_add(Span::new().hours(24)).unwrap();
    for idx in 2..200 {
        record_under(home.path(), &argv(&[&format!("cmd-{idx:03}")]), None, t_day).unwrap();
    }

    let t_new = t_day.checked_add(Span::new().hours(1)).unwrap();
    record_under(home.path(), &argv(&["cmd-200"]), None, t_new).unwrap();
    let after_201 = view_under(home.path(), t_new).unwrap();
    assert_eq!(after_201.len(), 200);
    let names: BTreeSet<&str> = after_201
        .iter()
        .map(|entry| entry.argv[0].as_str())
        .collect();
    assert!(!names.contains("cmd-000"));
    assert!(names.contains("cmd-200"));

    let t0 = ts("2026-10-01T00:00:00Z");
    let t7 = ts("2026-10-08T00:00:00Z");
    let t14 = ts("2026-10-15T00:00:00Z");

    let home_tie = tempfile::tempdir().unwrap();
    let mut tie_rows = vec![
        json!({
            "argv": ["older-tie"],
            "count": 2,
            "first_used": t0,
            "last_used": t0,
            "score": 2.0,
            "score_at": t0
        }),
        json!({
            "argv": ["newer-tie"],
            "count": 1,
            "first_used": t7,
            "last_used": t7,
            "score": 1.0,
            "score_at": t7
        }),
    ];
    for idx in 0..198 {
        tie_rows.push(json!({
            "argv": [format!("hot-{idx:03}")],
            "count": 10,
            "first_used": t14,
            "last_used": t14,
            "score": 10.0,
            "score_at": t14
        }));
    }
    let tie_path = paths::command_history_path_under(home_tie.path());
    std::fs::create_dir_all(tie_path.parent().unwrap()).unwrap();
    std::fs::write(
        &tie_path,
        serde_json::to_vec(&json!({ "version": 1, "commands": tie_rows })).unwrap(),
    )
    .unwrap();
    record_under(home_tie.path(), &argv(&["brand-new"]), None, t14).unwrap();
    let tie_names: BTreeSet<String> = view_under(home_tie.path(), t14)
        .unwrap()
        .into_iter()
        .map(|entry| entry.argv[0].clone())
        .collect();
    assert_eq!(tie_names.len(), 200);
    assert!(!tie_names.contains("older-tie"));
    assert!(tie_names.contains("newer-tie"));
    assert!(tie_names.contains("brand-new"));

    let home_count_lex = tempfile::tempdir().unwrap();
    let mut tie_rows_2 = vec![
        json!({
            "argv": ["aaa-low-count"],
            "count": 1,
            "first_used": t7,
            "last_used": t7,
            "score": 1.0,
            "score_at": t7
        }),
        json!({
            "argv": ["bbb-same-count"],
            "count": 2,
            "first_used": t7,
            "last_used": t7,
            "score": 1.0,
            "score_at": t7
        }),
        json!({
            "argv": ["zzz-same-count"],
            "count": 2,
            "first_used": t7,
            "last_used": t7,
            "score": 1.0,
            "score_at": t7
        }),
    ];
    for idx in 0..197 {
        tie_rows_2.push(json!({
            "argv": [format!("hot-{idx:03}")],
            "count": 10,
            "first_used": t14,
            "last_used": t14,
            "score": 10.0,
            "score_at": t14
        }));
    }
    let count_lex_path = paths::command_history_path_under(home_count_lex.path());
    std::fs::create_dir_all(count_lex_path.parent().unwrap()).unwrap();
    std::fs::write(
        &count_lex_path,
        serde_json::to_vec(&json!({ "version": 1, "commands": tie_rows_2 })).unwrap(),
    )
    .unwrap();
    record_under(home_count_lex.path(), &argv(&["new-1"]), None, t14).unwrap();
    let after_first_evict: BTreeSet<String> = view_under(home_count_lex.path(), t14)
        .unwrap()
        .into_iter()
        .map(|entry| entry.argv[0].clone())
        .collect();
    assert!(!after_first_evict.contains("aaa-low-count"));
    assert!(after_first_evict.contains("bbb-same-count"));
    assert!(after_first_evict.contains("zzz-same-count"));

    record_under(home_count_lex.path(), &argv(&["new-2"]), None, t14).unwrap();
    let after_second_evict: BTreeSet<String> = view_under(home_count_lex.path(), t14)
        .unwrap()
        .into_iter()
        .map(|entry| entry.argv[0].clone())
        .collect();
    assert!(after_second_evict.contains("bbb-same-count"));
    assert!(!after_second_evict.contains("zzz-same-count"));

    let home_hot = tempfile::tempdir().unwrap();
    let hot_rows: Vec<serde_json::Value> = (0..200)
        .map(|idx| {
            let at = t14.checked_add(Span::new().seconds(idx as i64)).unwrap();
            json!({
                "argv": [format!("strong-{idx:03}")],
                "count": 5,
                "first_used": at,
                "last_used": at,
                "score": 5.0,
                "score_at": at
            })
        })
        .collect();
    let hot_path = paths::command_history_path_under(home_hot.path());
    std::fs::create_dir_all(hot_path.parent().unwrap()).unwrap();
    std::fs::write(
        &hot_path,
        serde_json::to_vec(&json!({ "version": 1, "commands": hot_rows })).unwrap(),
    )
    .unwrap();
    let t_fresh = t14.checked_add(Span::new().seconds(500)).unwrap();
    record_under(home_hot.path(), &argv(&["fresh-one"]), None, t_fresh).unwrap();
    let hot_view = view_under(home_hot.path(), t_fresh).unwrap();
    assert_eq!(hot_view.len(), 200);
    assert!(
        hot_view
            .iter()
            .any(|entry| entry.argv == argv(&["fresh-one"]))
    );
    assert!(
        !hot_view
            .iter()
            .any(|entry| entry.argv == argv(&["strong-000"]))
    );
}

#[test]
fn forget_removes_entry_and_avoids_writes_when_missing_or_absent() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let record_path = paths::command_history_path_under(home.path());
    let history_dir = record_path.parent().unwrap();

    let fsyncs_before = testkit::fsync_count();
    assert!(!forget_under(home.path(), &argv(&["stats"])).unwrap());
    assert_eq!(testkit::fsync_count(), fsyncs_before);
    assert!(!record_path.exists());
    assert!(!history_dir.exists());

    let plain = argv(&["stats", "--window", "week"]);
    record_under(home.path(), &plain, None, now).unwrap();
    record_under(
        home.path(),
        &argv(&["agents", "logs", "@coder"]),
        Some("@coder"),
        now,
    )
    .unwrap();

    let bytes_before = std::fs::read(&record_path).unwrap();
    let fsyncs_before_noop = testkit::fsync_count();
    assert!(!forget_under(home.path(), &argv(&["doctor"])).unwrap());
    assert_eq!(testkit::fsync_count(), fsyncs_before_noop);
    assert_eq!(std::fs::read(&record_path).unwrap(), bytes_before);

    let slotted = argv(&["agents", "logs", "{target}"]);
    assert!(forget_under(home.path(), &slotted).unwrap());
    let remaining = view_under(home.path(), now).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].argv, plain);

    let fsyncs_before_repeat = testkit::fsync_count();
    assert!(!forget_under(home.path(), &slotted).unwrap());
    assert_eq!(testkit::fsync_count(), fsyncs_before_repeat);

    assert!(forget_under(home.path(), &plain).unwrap());
    assert!(view_under(home.path(), now).unwrap().is_empty());
}

#[test]
fn concurrent_records_serialize_under_lock_without_lost_updates() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let workers = 8usize;
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);

    for idx in 0..workers {
        let home_path = home.path().to_path_buf();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let shared = argv(&["agents", "logs", &format!("@worker-{idx}")]);
            let unique = argv(&["stats", "--worker", &idx.to_string()]);
            barrier.wait();
            record_under_with_timeout(
                &home_path,
                &shared,
                Some(&format!("@worker-{idx}")),
                now,
                None,
            )
            .unwrap();
            record_under_with_timeout(&home_path, &unique, None, now, None).unwrap();
        }));
    }

    for handle in handles {
        handle.join().unwrap();
    }

    let uses = view_under(home.path(), now).unwrap();
    assert_eq!(uses.len(), workers + 1);
    let shared = uses
        .iter()
        .find(|entry| entry.argv == argv(&["agents", "logs", "{target}"]))
        .unwrap();
    assert_eq!(shared.count, workers as u64);
    for idx in 0..workers {
        assert!(
            uses.iter()
                .any(|entry| entry.argv == argv(&["stats", "--worker", &idx.to_string()]))
        );
    }
}

#[test]
fn record_gives_up_after_one_second_on_a_held_lock() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let lock_path = paths::command_history_lock_under(home.path());

    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let holder_lock = lock_path.clone();
    let holder = std::thread::spawn(move || {
        let guard = crate::disk::lock::WorkspaceLock::acquire(&holder_lock).unwrap();
        ready_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(4));
        drop(guard);
    });
    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let started = Instant::now();
    let err = record_under(home.path(), &argv(&["stats"]), None, now);
    let elapsed = started.elapsed();
    let _ = release_tx.send(());
    holder.join().unwrap();

    assert!(
        matches!(
            &err,
            Err(CommandHistoryErr::Lock {
                source: crate::disk::lock::LockErr::Timeout { waited, .. },
                ..
            }) if *waited >= Duration::from_secs(1)
        ),
        "expected >=1s lock timeout, got {err:?} after {elapsed:?}"
    );
    assert_eq!(err.unwrap_err().path(), lock_path.as_path());
    assert!(
        elapsed < Duration::from_secs(4),
        "record_under must time out near 1 s rather than waiting for holder: {elapsed:?}"
    );
    assert!(!paths::command_history_path_under(home.path()).exists());

    let (brief_ready_tx, brief_ready_rx) = mpsc::channel();
    let brief_holder = std::thread::spawn(move || {
        let guard = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
        brief_ready_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        drop(guard);
    });
    brief_ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    record_under(home.path(), &argv(&["stats"]), None, now).unwrap();
    brief_holder.join().unwrap();
}

#[test]
fn record_tightens_existing_history_dir_to_0700() {
    let home = tempfile::tempdir().unwrap();
    let now = ts("2026-12-09T10:00:00Z");
    let record_path = paths::command_history_path_under(home.path());
    let history_dir = record_path.parent().unwrap();

    std::fs::create_dir_all(history_dir).unwrap();
    std::fs::set_permissions(history_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        std::fs::metadata(history_dir).unwrap().permissions().mode() & 0o7777,
        0o755
    );

    record_under(home.path(), &argv(&["stats"]), None, now).unwrap();
    assert_eq!(
        std::fs::metadata(history_dir).unwrap().permissions().mode() & 0o7777,
        0o700
    );
}
