use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Barrier};

use super::*;

fn ts(secs: i64) -> Timestamp {
    Timestamp::from_second(secs).expect("valid unix second")
}

#[test]
fn on_disk_format_is_one_json_object_per_line_with_unix_seconds_and_round_trips() {
    let home = tempfile::tempdir().unwrap();
    let first_text = "line one\n\"quoted\" \\ path — unicode";
    let first_ts = Timestamp::new(1_700_000_123, 456_789_000).unwrap();
    let second_ts = ts(1_700_000_200);

    assert!(record_under(home.path(), first_text, "brainstormer", first_ts).unwrap());
    assert!(record_under(home.path(), "run the tests", "forge", second_ts).unwrap());

    let path = paths::prompt_history_path_under(home.path());
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.ends_with('\n'), "file must end with newline: {raw:?}");
    let lines: Vec<&str> = raw.lines().collect();
    assert_eq!(lines.len(), 2, "expected 2 lines, got: {raw:?}");

    let first_json: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(
        first_json,
        serde_json::json!({
            "at": 1_700_000_123_i64,
            "text": first_text,
            "to": "brainstormer",
        })
    );
    assert!(first_json["at"].is_i64());

    let second_json: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(
        second_json,
        serde_json::json!({
            "at": 1_700_000_200_i64,
            "text": "run the tests",
            "to": "forge",
        })
    );

    let loaded = load_under(home.path()).unwrap();
    assert_eq!(
        loaded,
        vec![
            PromptEntry {
                at: second_ts,
                text: "run the tests".to_owned(),
                to: "forge".to_owned(),
            },
            PromptEntry {
                at: ts(1_700_000_123),
                text: first_text.to_owned(),
                to: "brainstormer".to_owned(),
            },
        ]
    );
}

#[test]
fn file_mode_is_0600_and_dir_mode_is_0700_including_tightening_existing_dir() {
    let fresh = tempfile::tempdir().unwrap();
    assert!(record_under(fresh.path(), "private task", "coder", ts(100)).unwrap());

    let fresh_path = paths::prompt_history_path_under(fresh.path());
    let fresh_dir = fresh_path.parent().unwrap();
    assert_eq!(
        std::fs::metadata(fresh_dir).unwrap().permissions().mode() & 0o7777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&fresh_path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let existing = tempfile::tempdir().unwrap();
    let existing_path = paths::prompt_history_path_under(existing.path());
    let existing_dir = existing_path.parent().unwrap();
    std::fs::create_dir_all(existing_dir).unwrap();
    std::fs::set_permissions(existing_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        &existing_path,
        "{\"at\":10,\"text\":\"old\",\"to\":\"coder\"}\n",
    )
    .unwrap();
    std::fs::set_permissions(&existing_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    assert!(record_under(existing.path(), "new", "reviewer", ts(20)).unwrap());
    assert_eq!(
        std::fs::metadata(existing_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&existing_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    std::fs::set_permissions(existing_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(forget_under(existing.path(), "old").unwrap());
    assert_eq!(
        std::fs::metadata(existing_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&existing_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn exact_text_repeat_moves_to_top_with_new_timestamp_and_target_without_adding_line() {
    let home = tempfile::tempdir().unwrap();
    assert!(record_under(home.path(), "alpha", "coder", ts(100)).unwrap());
    assert!(record_under(home.path(), "beta", "scout", ts(200)).unwrap());
    assert!(record_under(home.path(), "gamma", "forge", ts(300)).unwrap());
    assert!(record_under(home.path(), "alpha", "reviewer", ts(400)).unwrap());

    let path = paths::prompt_history_path_under(home.path());
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 3);
    assert_eq!(
        load_under(home.path()).unwrap(),
        vec![
            PromptEntry {
                at: ts(400),
                text: "alpha".to_owned(),
                to: "reviewer".to_owned(),
            },
            PromptEntry {
                at: ts(300),
                text: "gamma".to_owned(),
                to: "forge".to_owned(),
            },
            PromptEntry {
                at: ts(200),
                text: "beta".to_owned(),
                to: "scout".to_owned(),
            },
        ]
    );

    assert!(record_under(home.path(), "beta", "debugger", ts(400)).unwrap());
    assert!(record_under(home.path(), "alpha ", "coder", ts(400)).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 4);
    let texts: Vec<String> = load_under(home.path())
        .unwrap()
        .into_iter()
        .map(|entry| entry.text)
        .collect();
    assert_eq!(texts, vec!["alpha ", "beta", "alpha", "gamma"]);
}

#[test]
fn entry_cap_drops_oldest_past_200_entries() {
    let home = tempfile::tempdir().unwrap();
    let total = MAX_ENTRIES + 5;
    for idx in 0..total {
        assert!(
            record_under(
                home.path(),
                &format!("prompt-{idx:03}"),
                "coder",
                ts(1000 + idx as i64),
            )
            .unwrap()
        );
    }

    let loaded = load_under(home.path()).unwrap();
    assert_eq!(loaded.len(), MAX_ENTRIES);
    assert_eq!(
        loaded.first().unwrap().text,
        format!("prompt-{:03}", total - 1)
    );
    assert_eq!(loaded.last().unwrap().text, "prompt-005");
    assert!(
        loaded
            .iter()
            .all(|entry| !entry.text.starts_with("prompt-000"))
    );

    let path = paths::prompt_history_path_under(home.path());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap().lines().count(),
        MAX_ENTRIES
    );
}

#[test]
fn byte_cap_drops_oldest_past_2_mib() {
    let home = tempfile::tempdir().unwrap();
    let payload = "x".repeat(60 * 1024);
    let total = 40;
    for idx in 0..total {
        let text = format!("{idx:02}-{payload}");
        assert!(text.len() <= MAX_PROMPT_BYTES);
        assert!(record_under(home.path(), &text, "coder", ts(2000 + idx as i64)).unwrap());
    }

    let path = paths::prompt_history_path_under(home.path());
    let file_bytes = std::fs::metadata(&path).unwrap().len() as usize;
    assert!(
        file_bytes <= MAX_FILE_BYTES,
        "file bytes {file_bytes} exceeded MAX_FILE_BYTES {MAX_FILE_BYTES}"
    );
    assert!(
        file_bytes > MAX_FILE_BYTES - MAX_PROMPT_BYTES,
        "file bytes {file_bytes} dropped too many entries"
    );

    let loaded = load_under(home.path()).unwrap();
    assert!(loaded.len() < total);
    assert!(loaded.len() >= 30);
    let expected_newest = format!("{:02}-{payload}", total - 1);
    assert_eq!(loaded[0].text, expected_newest);
    let oldest_kept = total - loaded.len();
    assert_eq!(
        loaded.last().unwrap().text,
        format!("{oldest_kept:02}-{payload}")
    );
    for (offset, entry) in loaded.iter().enumerate() {
        let expected_idx = total - 1 - offset;
        assert_eq!(entry.at, ts(2000 + expected_idx as i64));
    }
}

#[test]
fn empty_and_over_64kib_prompts_are_not_recorded_and_exact_64kib_is_recorded() {
    let home = tempfile::tempdir().unwrap();
    let path = paths::prompt_history_path_under(home.path());
    let dir = path.parent().unwrap();

    assert!(!record_under(home.path(), "", "coder", ts(100)).unwrap());
    assert!(!dir.exists());
    assert!(!path.exists());

    let too_large = "a".repeat(MAX_PROMPT_BYTES + 1);
    assert!(!record_under(home.path(), &too_large, "coder", ts(101)).unwrap());
    assert!(!dir.exists());
    assert!(!path.exists());

    let exact_limit = "b".repeat(MAX_PROMPT_BYTES);
    assert!(record_under(home.path(), &exact_limit, "coder", ts(102)).unwrap());
    assert!(!record_under(home.path(), "", "coder", ts(103)).unwrap());
    assert!(!record_under(home.path(), &too_large, "coder", ts(104)).unwrap());

    let loaded = load_under(home.path()).unwrap();
    assert_eq!(
        loaded,
        vec![PromptEntry {
            at: ts(102),
            text: exact_limit,
            to: "coder".to_owned(),
        }]
    );
}

#[test]
fn load_returns_newest_first_handles_absent_file_and_skips_malformed_rows() {
    let home = tempfile::tempdir().unwrap();
    let path = paths::prompt_history_path_under(home.path());
    let dir = path.parent().unwrap();

    assert_eq!(load_under(home.path()).unwrap(), Vec::new());
    assert!(!dir.exists());
    assert!(!path.exists());

    std::fs::create_dir_all(dir).unwrap();
    let mut raw = Vec::new();
    raw.extend_from_slice(b"{\"at\":100,\"text\":\"oldest\",\"to\":\"coder\"}\n");
    raw.extend_from_slice(b"{not valid json\n");
    raw.extend_from_slice(b"\n");
    raw.extend_from_slice(b"{\"at\":150,\"text\":\"missing target\"}\n");
    raw.extend_from_slice(b"{\"at\":\"2026-01-01T00:00:00Z\",\"text\":\"iso\",\"to\":\"coder\"}\n");
    raw.extend_from_slice(b"\xff\xfe\xfd\n");
    raw.extend_from_slice(b"{\"at\":200,\"text\":\"middle\",\"to\":\"reviewer\"}\n");
    raw.extend_from_slice(b"{\"at\":250,\"text\":\"truncated");
    raw.extend_from_slice(b"\n");
    raw.extend_from_slice(b"{\"at\":300,\"text\":\"newest\",\"to\":\"forge\"}\n");
    std::fs::write(&path, raw).unwrap();

    assert_eq!(
        load_under(home.path()).unwrap(),
        vec![
            PromptEntry {
                at: ts(300),
                text: "newest".to_owned(),
                to: "forge".to_owned(),
            },
            PromptEntry {
                at: ts(200),
                text: "middle".to_owned(),
                to: "reviewer".to_owned(),
            },
            PromptEntry {
                at: ts(100),
                text: "oldest".to_owned(),
                to: "coder".to_owned(),
            },
        ]
    );

    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(
        load_under(home.path()),
        Err(PromptHistoryErr::Read { .. })
    ));
}

#[test]
fn forget_removes_one_entry_and_reports_whether_it_did() {
    let home = tempfile::tempdir().unwrap();
    let path = paths::prompt_history_path_under(home.path());
    let dir = path.parent().unwrap();

    assert!(!forget_under(home.path(), "absent").unwrap());
    assert!(!dir.exists());
    assert!(!path.exists());

    assert!(record_under(home.path(), "one", "coder", ts(100)).unwrap());
    assert!(record_under(home.path(), "two", "scout", ts(200)).unwrap());
    assert!(record_under(home.path(), "three", "forge", ts(300)).unwrap());

    assert!(!forget_under(home.path(), "missing").unwrap());
    assert_eq!(load_under(home.path()).unwrap().len(), 3);

    assert!(forget_under(home.path(), "two").unwrap());
    assert!(!forget_under(home.path(), "two").unwrap());
    assert_eq!(
        load_under(home.path()).unwrap(),
        vec![
            PromptEntry {
                at: ts(300),
                text: "three".to_owned(),
                to: "forge".to_owned(),
            },
            PromptEntry {
                at: ts(100),
                text: "one".to_owned(),
                to: "coder".to_owned(),
            },
        ]
    );

    assert!(forget_under(home.path(), "three").unwrap());
    assert!(forget_under(home.path(), "one").unwrap());
    assert_eq!(load_under(home.path()).unwrap(), Vec::new());
}

#[test]
fn delete_reports_existence_never_recreates_and_record_after_delete_starts_fresh() {
    let home = tempfile::tempdir().unwrap();
    let path = paths::prompt_history_path_under(home.path());
    let dir = path.parent().unwrap();

    assert!(!delete_under(home.path()).unwrap());
    assert!(!dir.exists());
    assert!(!path.exists());

    assert!(record_under(home.path(), "before delete", "coder", ts(100)).unwrap());
    assert!(path.exists());

    assert!(delete_under(home.path()).unwrap());
    assert!(!path.exists());
    assert_eq!(load_under(home.path()).unwrap(), Vec::new());
    assert!(!path.exists());

    assert!(!delete_under(home.path()).unwrap());
    assert!(!path.exists());

    assert!(record_under(home.path(), "after delete", "forge", ts(200)).unwrap());
    assert!(path.exists());
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        load_under(home.path()).unwrap(),
        vec![PromptEntry {
            at: ts(200),
            text: "after delete".to_owned(),
            to: "forge".to_owned(),
        }]
    );

    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(
        delete_under(home.path()),
        Err(PromptHistoryErr::Delete { .. })
    ));
}

#[test]
fn concurrent_writers_under_lock_do_not_lose_entries() {
    let home = tempfile::tempdir().unwrap();
    let home_path = Arc::new(home.path().to_path_buf());
    let barrier = Arc::new(Barrier::new(2));
    let per_writer = 25;

    let mut handles = Vec::new();
    for writer_id in 0..2 {
        let home_path = Arc::clone(&home_path);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for idx in 0..per_writer {
                let recorded = record_under(
                    &home_path,
                    &format!("writer-{writer_id}-prompt-{idx:02}"),
                    "coder",
                    ts(5000 + (writer_id * 100 + idx) as i64),
                )
                .unwrap();
                assert!(recorded);
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let loaded = load_under(home.path()).unwrap();
    let observed: BTreeSet<String> = loaded.into_iter().map(|entry| entry.text).collect();
    let expected: BTreeSet<String> = (0..2)
        .flat_map(|writer_id| {
            (0..per_writer).map(move |idx| format!("writer-{writer_id}-prompt-{idx:02}"))
        })
        .collect();
    assert_eq!(observed, expected);
}

#[test]
fn errors_do_not_leak_prompt_text_and_report_dir_failure() {
    let home = tempfile::tempdir().unwrap();
    let path = paths::prompt_history_path_under(home.path());
    let dir = path.parent().unwrap();
    std::fs::write(dir, b"not a directory").unwrap();

    let sentinel = "prompt-body-marker-9f3a";
    let err = record_under(home.path(), sentinel, "coder", ts(100))
        .expect_err("file blocking launch-history dir must fail");
    assert!(matches!(err, PromptHistoryErr::Dir { .. }), "{err:?}");
    assert!(!err.to_string().contains(sentinel), "{err}");
    assert!(!format!("{err:?}").contains(sentinel), "{err:?}");
}

#[test]
fn delete_removes_leftover_temp_siblings_under_lock_without_touching_other_files() {
    let home = tempfile::tempdir().unwrap();
    let path = paths::prompt_history_path_under(home.path());
    let dir = path.parent().unwrap();

    assert!(record_under(home.path(), "secret prompt", "coder", ts(100)).unwrap());
    let sibling = dir.join("prompts.jsonl.tmp.42424.0123456789abcdef0123456789abcdef");
    let unrelated = dir.join("combinations.json");
    std::fs::write(
        &sibling,
        b"{\"at\":100,\"text\":\"secret\",\"to\":\"coder\"}\n",
    )
    .unwrap();
    std::fs::write(&unrelated, b"{}\n").unwrap();

    assert!(delete_under(home.path()).unwrap());
    assert!(!path.exists());
    assert!(!sibling.exists(), "leftover temp sibling must be removed");
    assert!(unrelated.exists(), "unrelated files must remain untouched");

    let orphan_only = dir.join("prompts.jsonl.tmp.99999.fedcba9876543210fedcba9876543210");
    std::fs::write(
        &orphan_only,
        b"{\"at\":200,\"text\":\"orphan\",\"to\":\"coder\"}\n",
    )
    .unwrap();
    assert!(delete_under(home.path()).unwrap());
    assert!(
        !orphan_only.exists(),
        "orphan temp sibling without prompts.jsonl must also be removed"
    );
    assert!(unrelated.exists());
}

#[test]
fn record_rechecks_prompt_history_setting_uncached_before_writing() {
    let home = tempfile::tempdir().unwrap();
    let config_path = home.path().join("config.toml");
    let path = paths::prompt_history_path_under(home.path());

    assert!(
        crate::config::MachineConfig::load_palette_from(&config_path)
            .unwrap()
            .prompt_history
    );
    assert!(record_under(home.path(), "allowed while on", "coder", ts(100)).unwrap());
    assert!(path.exists());

    std::fs::write(&config_path, "[palette]\nprompt_history = false\n").unwrap();
    assert!(delete_under(home.path()).unwrap());
    assert!(!path.exists());

    assert!(
        !record_under(home.path(), "blocked after off", "coder", ts(200)).unwrap(),
        "record_under must recheck prompt_history uncached and skip when false"
    );
    assert!(
        !path.exists(),
        "disabled prompt_history must not recreate prompts.jsonl"
    );

    std::fs::write(&config_path, "[palette]\nprompt_history = true\n").unwrap();
    assert!(
        record_under(home.path(), "allowed again", "coder", ts(300)).unwrap(),
        "re-enabling prompt_history must allow recording immediately"
    );
    assert_eq!(load_under(home.path()).unwrap().len(), 1);
    assert_eq!(load_under(home.path()).unwrap()[0].text, "allowed again");
}
