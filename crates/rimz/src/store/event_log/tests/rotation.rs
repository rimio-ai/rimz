use std::time::{Duration, SystemTime};

use tempfile::tempdir;

use super::*;
use crate::disk::atomic;

#[test]
fn rotate_skips_missing_or_below_threshold_logs() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("missing.log.jsonl");
    let missing_archive = dir.path().join("missing.archive");
    let outcome = rotate(&missing, &missing_archive, 1).unwrap();
    assert_eq!(outcome, RotationOutcome::Skipped { current_bytes: 0 });

    let dir = tempdir().unwrap();
    let path = dir.path().join("events.log.jsonl");
    let archive_dir = dir.path().join("events.log.archive");
    append(&path, &test_event("event.emit")).unwrap();

    let outcome = rotate(&path, &archive_dir, 1_000_000).unwrap();
    assert!(matches!(outcome, RotationOutcome::Skipped { current_bytes } if current_bytes > 0));
    assert!(path.exists(), "active log preserved when below threshold");
    assert!(
        !archive_dir.exists(),
        "archive dir not created when skipped"
    );
}

#[test]
fn rotate_renames_active_log_into_archive() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.log.jsonl");
    let archive_dir = dir.path().join("events.log.archive");
    append(&path, &test_event("event.emit")).unwrap();

    let outcome = rotate(&path, &archive_dir, 1).unwrap();
    let RotationOutcome::Rotated {
        archive_path,
        bytes_rotated,
    } = outcome
    else {
        panic!("expected rotated outcome");
    };
    assert!(bytes_rotated > 0);
    assert!(!path.exists(), "active log moved");
    assert!(archive_path.exists(), "archive file present");
    let name = archive_path.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("events.") && name.ends_with(".jsonl"));

    let archived = read_all(&archive_path).unwrap();
    assert_eq!(methods(&archived), ["event.emit"]);
}

#[test]
fn rotate_syncs_the_log_before_renaming() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.log.jsonl");
    let archive_dir = dir.path().join("events.log.archive");
    append(&path, &test_event("event.emit")).unwrap();

    let before = atomic::testkit::fsync_count();
    let outcome = rotate(&path, &archive_dir, 1).unwrap();
    assert!(outcome.is_rotated());
    assert_eq!(
        atomic::testkit::fsync_count() - before,
        3,
        "one log fdatasync before the rename plus the two directory syncs"
    );
}

#[test]
fn prune_archive_io_failure_preserves_display_and_source() {
    let dir = tempdir().unwrap();
    let archive_dir = dir.path().join("events.log.archive");
    std::fs::write(&archive_dir, b"not a directory").unwrap();

    let error = prune_archive(&archive_dir, Duration::ZERO).unwrap_err();
    let message = error.to_string();
    assert!(message.starts_with("cannot access "), "{message}");
    assert!(message.contains(archive_dir.to_str().unwrap()), "{message}");
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .downcast_ref::<std::io::Error>()
            .is_some()
    );
}

#[test]
fn prune_archive_removes_only_stale_files() {
    let dir = tempdir().unwrap();
    let archive_dir = dir.path().join("events.log.archive");
    std::fs::create_dir_all(&archive_dir).unwrap();

    let stale_name = format!("events.{}.jsonl", uuid::Uuid::now_v7().simple());
    let fresh_name = format!("events.{}.jsonl", uuid::Uuid::now_v7().simple());
    let unrelated_name = "operator-notes.txt";
    let stale = archive_dir.join(&stale_name);
    let fresh = archive_dir.join(&fresh_name);
    let unrelated = archive_dir.join(unrelated_name);
    std::fs::write(&stale, b"old\n").unwrap();
    std::fs::write(&fresh, b"new\n").unwrap();
    std::fs::write(&unrelated, b"keep me\n").unwrap();

    let old = SystemTime::now() - Duration::from_secs(7_200);
    std::fs::File::open(&stale)
        .unwrap()
        .set_modified(old)
        .unwrap();
    std::fs::File::open(&unrelated)
        .unwrap()
        .set_modified(old)
        .unwrap();

    let outcome = prune_archive(&archive_dir, Duration::from_secs(3_600)).unwrap();
    assert_eq!(outcome.files_removed, 1);
    assert!(outcome.bytes_removed > 0);
    assert!(!stale.exists());
    assert!(fresh.exists());
    assert!(
        unrelated.exists(),
        "foreign files in archive dir are left alone"
    );
}

#[test]
fn newest_archives_and_prune_ignore_non_uuid_names_and_directories() {
    let dir = tempdir().unwrap();
    let archive_dir = dir.path().join("events.log.archive");
    std::fs::create_dir_all(&archive_dir).unwrap();

    let stale = archive_dir.join("events.00000000000000000000000000000001.jsonl");
    let fresh = archive_dir.join("events.00000000000000000000000000000002.jsonl");
    let overlap = archive_dir.join("events.jsonl");
    let sorts_after = archive_dir.join("events.new.jsonl");
    let short_hex = archive_dir.join("events.000000.jsonl");
    let uppercase = archive_dir.join("events.0000000000000000000000000000000A.jsonl");
    let dir_entry = archive_dir.join("events.ffffffffffffffffffffffffffffffff.jsonl");

    for file in [
        &stale,
        &fresh,
        &overlap,
        &sorts_after,
        &short_hex,
        &uppercase,
    ] {
        std::fs::write(file, b"payload\n").unwrap();
    }
    std::fs::create_dir(&dir_entry).unwrap();

    let old = SystemTime::now() - Duration::from_secs(7_200);
    for aged in [&stale, &overlap, &sorts_after, &short_hex, &uppercase] {
        std::fs::File::open(aged)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    assert_eq!(
        newest_archives(&archive_dir, 1).unwrap(),
        vec![fresh.clone()]
    );
    assert_eq!(
        newest_archives(&archive_dir, 10).unwrap(),
        vec![stale.clone(), fresh.clone()]
    );

    let outcome = prune_archive(&archive_dir, Duration::from_secs(3_600)).unwrap();
    assert_eq!(outcome.files_removed, 1);
    assert!(!stale.exists());
    for kept in [
        &fresh,
        &overlap,
        &sorts_after,
        &short_hex,
        &uppercase,
        &dir_entry,
    ] {
        assert!(kept.exists(), "expected {} to survive", kept.display());
    }
}
