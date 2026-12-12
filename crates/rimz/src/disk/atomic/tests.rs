use super::*;
use serde_json::json;
use tempfile::tempdir;

#[test]
fn staged_replacement_syncs_and_keeps_open_readers_on_the_old_file() {
    use std::io::Read;

    let dir = tempdir().unwrap();
    let staged = dir.path().join("staged");
    let destination = dir.path().join("published");
    std::fs::write(&destination, b"old").unwrap();
    let mut reader = File::open(&destination).unwrap();
    std::fs::write(&staged, b"new").unwrap();
    let before = testkit::fsync_count();
    publish_staged_replace(&staged, &destination).unwrap();
    let syncs = testkit::fsync_count() - before;
    let mut old = String::new();
    reader.read_to_string(&mut old).unwrap();
    assert_eq!(
        (
            std::fs::read(&destination).unwrap(),
            old,
            staged.exists(),
            syncs
        ),
        (b"new".to_vec(), "old".to_owned(), false, 2)
    );
}

#[test]
fn staged_publication_refuses_existing_entries_without_consuming_the_stage() {
    let mut observed = Vec::new();
    let mut expected = Vec::new();
    for directory in [false, true] {
        for occupant in ["absent", "file", "directory", "symlink"] {
            let dir = tempdir().unwrap();
            let staging = dir.path().join("staging");
            std::fs::create_dir(&staging).unwrap();
            let staged = staging.join("item");
            let destination = dir.path().join("destination");
            if directory {
                std::fs::create_dir(&staged).unwrap();
            }
            let payload = |path: &Path| {
                if directory {
                    path.join("payload")
                } else {
                    path.to_owned()
                }
            };
            std::fs::write(payload(&staged), b"staged bytes").unwrap();
            match occupant {
                "file" => std::fs::write(&destination, b"existing bytes").unwrap(),
                "directory" => std::fs::create_dir(&destination).unwrap(),
                "symlink" => {
                    std::os::unix::fs::symlink("missing", &destination).unwrap();
                }
                _ => {}
            }
            let before = testkit::fsync_count();
            let result = publish_staged_no_replace(&staged, &destination);
            let syncs = testkit::fsync_count() - before;
            let correct_outcome = if occupant == "absent" {
                result.is_ok()
            } else {
                matches!(result, Err(AtomicErr::Exists { path }) if path == destination)
            };
            let stage_kept = std::fs::read(payload(&staged)).ok();
            let destination_kept = match occupant {
                "absent" => {
                    std::fs::read(payload(&destination)).is_ok_and(|bytes| bytes == b"staged bytes")
                }
                "file" => std::fs::read(&destination).is_ok_and(|bytes| bytes == b"existing bytes"),
                "directory" => std::fs::read_dir(&destination)
                    .is_ok_and(|mut entries| entries.next().is_none()),
                "symlink" => std::fs::read_link(&destination)
                    .is_ok_and(|target| target == Path::new("missing")),
                _ => unreachable!(),
            };
            observed.push((
                directory,
                occupant,
                correct_outcome,
                staged.exists(),
                stage_kept,
                destination_kept,
                syncs,
            ));
            expected.push((
                directory,
                occupant,
                true,
                occupant != "absent",
                (occupant != "absent").then(|| b"staged bytes".to_vec()),
                true,
                u64::from(occupant == "absent"),
            ));
        }
    }
    assert_eq!(observed, expected);
}

#[test]
fn sync_tree_flushes_read_only_files_and_directories_without_following_symlinks() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir_all(tree.join("objects")).unwrap();
    let object = tree.join("objects/object");
    std::fs::write(&object, b"Git object").unwrap();
    std::fs::set_permissions(&object, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::os::unix::fs::symlink("/nonexistent/pack-target", tree.join("external")).unwrap();
    let before = testkit::fsync_count();
    sync_tree(&tree).unwrap();
    assert!(
        testkit::fsync_count() - before >= 3,
        "the object and both directories need durability barriers"
    );
    assert!(sync_tree(&tree.join("missing")).is_err());
}

#[test]
fn io_errors_name_the_path_that_failed() {
    let dir = tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"blocker").unwrap();
    let io_path = |err: AtomicErr| match err {
        AtomicErr::Io { path, .. } => path,
        other => panic!("expected Io, got {other:?}"),
    };
    assert_eq!(
        io_path(write_temp_then_rename(&blocker.join("a.json"), &json!({})).unwrap_err()),
        blocker
    );
    assert_eq!(
        io_path(write_bytes_atomically(&blocker.join("b"), b"x").unwrap_err()),
        blocker
    );
    assert_eq!(
        io_path(append_record_bytes(&blocker.join("c.jsonl"), b"x\n").unwrap_err()),
        blocker
    );
    let missing = dir.path().join("missing");
    assert_eq!(io_path(sync_file_data(&missing).unwrap_err()), missing);
    assert_eq!(io_path(truncate_file(&missing, 0).unwrap_err()), missing);
    assert_eq!(io_path(sync_dir(&missing).unwrap_err()), missing);
    let absent_src = dir.path().join("absent");
    assert_eq!(
        io_path(link_executable_atomically(&absent_src, &dir.path().join("dst")).unwrap_err()),
        absent_src
    );
}

#[test]
fn temp_rename_writes_pretty_json_with_trailing_newline() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("nested/file.json");
    write_temp_then_rename(&path, &json!({ "a": 1, "b": "two" })).unwrap();
    let read = std::fs::read_to_string(&path).unwrap();
    assert!(read.ends_with('\n'));
    let parsed: serde_json::Value = serde_json::from_str(&read).unwrap();
    assert_eq!(parsed["a"], 1);
}

#[test]
fn temp_rename_cache_compact_writes_single_line_json() {
    #[derive(Serialize)]
    struct Sample {
        a: u8,
        b: &'static str,
    }

    let dir = tempdir().unwrap();
    let path = dir.path().join("cache.json");
    write_temp_then_rename_cache_compact(&path, &Sample { a: 1, b: "two" }).unwrap();

    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        r#"{"a":1,"b":"two"}"#.to_owned() + "\n"
    );
}

#[test]
fn raw_atomic_write_preserves_bytes_without_newline() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("raw.bin");

    write_bytes_atomically(&path, b"raw bytes").unwrap();

    assert_eq!(std::fs::read(path).unwrap(), b"raw bytes");
}

#[test]
fn executable_link_replaces_destination_and_survives_source_sweep() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempdir().unwrap();
    let source_dir = dir.path().join("builds/old");
    let source = source_dir.join("rimz");
    let destination = dir.path().join("ws/test-abcd/rimz");
    write_executable_bytes_atomically(&source, b"stable build").unwrap();
    write_executable_bytes_atomically(&destination, b"obsolete build").unwrap();

    link_executable_atomically(&source, &destination).unwrap();

    assert_eq!(
        std::fs::metadata(&source).unwrap().ino(),
        std::fs::metadata(&destination).unwrap().ino(),
    );
    std::fs::remove_dir_all(source_dir).unwrap();
    assert_eq!(std::fs::read(destination).unwrap(), b"stable build");
}

#[test]
fn executable_link_idempotency_leaves_no_temp_sibling() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("builds/current/rimz");
    let destination = dir.path().join("workspaces/ws_test/rimz");
    write_executable_bytes_atomically(&source, b"stable build").unwrap();

    link_executable_atomically(&source, &destination).unwrap();
    link_executable_atomically(&source, &destination).unwrap();

    let temp_count = std::fs::read_dir(destination.parent().unwrap())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("rimz.tmp."))
        })
        .count();
    assert_eq!(temp_count, 0);
    assert_eq!(std::fs::read(destination).unwrap(), b"stable build");
}

#[test]
fn executable_copy_rejection_preserves_destination_and_cleans_temp() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    let destination = dir.path().join("destination");
    std::fs::write(&source, b"new build").unwrap();
    for existing in [false, true] {
        if existing {
            std::fs::write(&destination, b"old build").unwrap();
        }
        let result = copy_executable_atomically(&source, &destination, |tmp| {
            assert_eq!(std::fs::read(tmp).unwrap(), b"new build");
            Err::<(), _>(AtomicErr::io(tmp)(io::Error::other("rejected")))
        });
        assert!(result.is_err(), "a rejected copy must not publish");
        if existing {
            assert_eq!(std::fs::read(&destination).unwrap(), b"old build");
        } else {
            assert!(!destination.exists());
        }
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            if existing { 2 } else { 1 }
        );
    }
}

#[test]
fn durable_and_cache_replacements_keep_fsync_classes() {
    let dir = tempdir().unwrap();
    let before = testkit::fsync_count();
    write_temp_then_rename(&dir.path().join("durable.json"), &json!({ "a": 1 })).unwrap();
    let durable = testkit::fsync_count();
    write_temp_then_rename_cache(&dir.path().join("cache.json"), &json!({ "a": 1 })).unwrap();

    assert_eq!(durable - before, 2, "temp file and parent dir sync");
    assert_eq!(
        testkit::fsync_count(),
        durable,
        "cache replacement skips sync"
    );
    let source = dir.path().join("executable");
    write_executable_bytes_atomically(&source, b"build").unwrap();
    let written = testkit::fsync_count();
    copy_executable_atomically(&source, &dir.path().join("copy"), |_| {
        Ok::<(), AtomicErr>(())
    })
    .unwrap();
    assert_eq!(
        testkit::fsync_count() - written,
        written - durable,
        "copy has the executable write's durable sync class"
    );
}

#[test]
fn private_replacement_enforces_owner_only_mode() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("private.json");

    write_private_temp_then_rename(&path, &json!({ "private": true })).unwrap();

    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn failed_temp_rename_cleans_its_temp_file() {
    struct Broken;

    impl serde::Serialize for Broken {
        fn serialize<S>(&self, _serializer: S) -> std::result::Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            Err(serde::ser::Error::custom("boom"))
        }
    }

    let dir = tempdir().unwrap();
    let path = dir.path().join("file.json");

    let _ = write_temp_then_rename_cache(&path, &Broken).unwrap_err();

    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("file.json.tmp."))
        })
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn stale_temp_sibling_sweep_keeps_other_files() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("file.json");
    let stale = dir.path().join("file.json.tmp.1.dead");
    let other = dir.path().join("other.json.tmp.1.dead");
    std::fs::write(&stale, b"stale").unwrap();
    std::fs::write(&other, b"other").unwrap();

    assert_eq!(
        sweep_stale_temp_siblings(&path, Duration::from_secs(3600)),
        0
    );
    assert!(stale.exists());

    let removed = sweep_stale_temp_siblings(&path, Duration::ZERO);

    assert_eq!(removed, 1);
    assert!(!stale.exists());
    assert!(other.exists());
}

#[test]
fn append_record_bytes_appends_verbatim() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("log.jsonl");
    let before = testkit::fsync_count();
    append_record_bytes(&path, b"first\n").unwrap();
    let after_create = testkit::fsync_count();
    assert_eq!(after_create - before, 1);
    append_record_bytes(&path, b"second\n").unwrap();
    assert_eq!(testkit::fsync_count() - after_create, 0);
    assert_eq!(std::fs::read(&path).unwrap(), b"first\nsecond\n");
}

#[test]
fn explicit_modes_survive_restrictive_umask() {
    if std::env::var_os("RIMZ_TEST_EXPLICIT_MODES").is_none() {
        let output = std::process::Command::new("sh")
            .args([
                "-c",
                "umask 077; exec \"$1\" --exact \"$2\" --nocapture",
                "sh",
            ])
            .arg(std::env::current_exe().unwrap())
            .arg("disk::atomic::tests::explicit_modes_survive_restrictive_umask")
            .env("RIMZ_TEST_EXPLICIT_MODES", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let dir = tempdir().unwrap();
    let nested = dir.path().join("history/effort");
    create_dir_all_mode(&nested, 0o2775).unwrap();
    assert_eq!(
        std::fs::metadata(&nested).unwrap().permissions().mode() & 0o7777,
        0o2775,
        "the requested directory must remain group-writable"
    );
    assert_eq!(
        std::fs::metadata(nested.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o7777,
        0o700,
        "ancestors must follow the umask without setgid"
    );
    let segment = nested.join("day.jsonl");
    append_record_bytes_mode(&segment, b"first\n", 0o664).unwrap();
    append_record_bytes_mode(&segment, b"second\n", 0o664).unwrap();
    assert_eq!(std::fs::read(&segment).unwrap(), b"first\nsecond\n");
    assert_eq!(
        std::fs::metadata(&segment).unwrap().permissions().mode() & 0o777,
        0o664
    );
    std::fs::set_permissions(&segment, std::fs::Permissions::from_mode(0o600)).unwrap();
    append_record_bytes_mode(&segment, b"third\n", 0o664).unwrap();
    assert_eq!(
        std::fs::metadata(&segment).unwrap().permissions().mode() & 0o777,
        0o600
    );
    write_bytes_atomically_mode(&segment, b"totals\n", 0o664).unwrap();
    assert_eq!(
        std::fs::metadata(&segment).unwrap().permissions().mode() & 0o777,
        0o664
    );
    let executable = nested.join("tool");
    write_executable_bytes_atomically(&executable, b"#!/bin/sh\n").unwrap();
    assert_eq!(
        std::fs::metadata(&executable).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let lock = nested.join("maintain.lock");
    let held = crate::disk::lock::WorkspaceLock::try_acquire_mode(&lock, 0o664)
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::metadata(&lock).unwrap().permissions().mode() & 0o777,
        0o664
    );
    assert!(
        crate::disk::lock::WorkspaceLock::try_acquire_mode(&lock, 0o664)
            .unwrap()
            .is_none()
    );
    drop(held);
}

#[test]
fn publish_if_absent_keeps_the_first_complete_copy() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("migrated.jsonl");
    write_bytes_if_absent_mode(&path, b"original\n", 0o664).unwrap();
    write_bytes_if_absent_mode(&path, b"replacement\n", 0o664).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"original\n",
        "migration must never overwrite a concurrently published or compacted copy"
    );
}

#[test]
fn truncate_file_cuts_to_the_requested_length() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("log.jsonl");
    append_record_bytes(&path, b"keep\ncut\n").unwrap();
    let before = testkit::fsync_count();
    truncate_file(&path, 5).unwrap();
    assert_eq!(testkit::fsync_count() - before, 1);
    assert_eq!(std::fs::read(&path).unwrap(), b"keep\n");
}

#[test]
fn created_directories_sync_each_new_parent_entry() {
    let dir = tempdir().unwrap();
    let leaf = dir.path().join("a/b/c");
    let before = testkit::fsync_count();
    create_dir_all_mode(&leaf, 0o755).unwrap();
    assert_eq!(testkit::fsync_count() - before, 3);
    let after = testkit::fsync_count();
    create_dir_all_mode(&leaf, 0o755).unwrap();
    assert_eq!(testkit::fsync_count() - after, 0);
}

#[test]
fn symlink_atomically_replaces_non_directories_and_refuses_directories() {
    let dir = tempdir().unwrap();
    let link = dir.path().join("nested/entry");
    let first = Path::new("first-target");
    let second = Path::new("second-target");

    let before = testkit::fsync_count();
    symlink_atomically(first, &link).unwrap();
    assert_eq!(testkit::fsync_count() - before, 1);
    assert_eq!(std::fs::read_link(&link).unwrap(), first);

    symlink_atomically(second, &link).unwrap();
    assert_eq!(std::fs::read_link(&link).unwrap(), second);

    let file = dir.path().join("regular");
    std::fs::write(&file, b"old").unwrap();
    symlink_atomically(first, &file).unwrap();
    assert_eq!(std::fs::read_link(&file).unwrap(), first);

    let occupied = dir.path().join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep"), b"keep").unwrap();
    let before_err = testkit::fsync_count();
    let err = symlink_atomically(first, &occupied).unwrap_err();
    assert_eq!(testkit::fsync_count() - before_err, 0);
    assert!(
        matches!(
            err,
            AtomicErr::Io { ref path, ref source }
                if path == &occupied && source.kind() == io::ErrorKind::IsADirectory
        ),
        "expected IsADirectory at {occupied:?}, got {err:?}"
    );
    assert!(std::fs::symlink_metadata(&occupied).unwrap().is_dir());
    assert_eq!(std::fs::read(occupied.join("keep")).unwrap(), b"keep");
    let leftovers = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("occupied.tmp."))
        })
        .count();
    assert_eq!(leftovers, 0);

    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let empty_err = symlink_atomically(first, &empty).unwrap_err();
    assert!(
        matches!(
            empty_err,
            AtomicErr::Io { ref path, ref source }
                if path == &empty && source.kind() == io::ErrorKind::IsADirectory
        ),
        "expected IsADirectory at {empty:?}, got {empty_err:?}"
    );
    assert!(std::fs::symlink_metadata(&empty).unwrap().is_dir());
}

#[test]
fn single_component_and_relative_paths_work_without_directory_prefix() {
    if std::env::var_os("RIMZ_TEST_RELATIVE_ATOMIC").is_none() {
        let dir = tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "disk::atomic::tests::single_component_and_relative_paths_work_without_directory_prefix",
                "--nocapture",
            ])
            .current_dir(dir.path())
            .env("RIMZ_TEST_RELATIVE_ATOMIC", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let before = testkit::fsync_count();
    write_bytes_atomically(Path::new("single.txt"), b"hello").unwrap();
    assert_eq!(std::fs::read("single.txt").unwrap(), b"hello");
    assert_eq!(testkit::fsync_count() - before, 2);

    let before = testkit::fsync_count();
    append_record_bytes(Path::new("single.jsonl"), b"line\n").unwrap();
    assert_eq!(std::fs::read("single.jsonl").unwrap(), b"line\n");
    assert_eq!(testkit::fsync_count() - before, 1);

    let before = testkit::fsync_count();
    create_dir_all_mode(Path::new("single_dir"), 0o755).unwrap();
    assert!(Path::new("single_dir").is_dir());
    assert_eq!(testkit::fsync_count() - before, 1);

    let before = testkit::fsync_count();
    create_dir_all_mode(Path::new("a/b"), 0o755).unwrap();
    assert!(Path::new("a/b").is_dir());
    assert_eq!(testkit::fsync_count() - before, 2);
}

#[test]
fn create_dir_all_mode_never_exposes_umask_restricted_mode_to_concurrent_callers() {
    if std::env::var_os("RIMZ_TEST_DIR_MODE_RACE").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "disk::atomic::tests::create_dir_all_mode_never_exposes_umask_restricted_mode_to_concurrent_callers",
                "--nocapture",
            ])
            .env("RIMZ_TEST_DIR_MODE_RACE", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
    let dir = tempdir().unwrap();
    for round in 0..200 {
        let target = dir.path().join(format!("dir-{round}"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let target = target.clone();
                let barrier = barrier.clone();
                scope.spawn(move || {
                    barrier.wait();
                    create_dir_all_mode(&target, 0o755).unwrap();
                    let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode, 0o755, "round {round} saw mode {mode:o}");
                });
            }
        });
    }
}

#[test]
fn hidden_temp_sibling_is_dot_prefixed_and_recognized_as_orphan_temp() {
    let staged = hidden_temp_sibling(Path::new("/tmp/20261212"));
    assert_eq!(staged.parent(), Some(Path::new("/tmp")));
    let name = staged.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with(".20261212.tmp."), "{name}");
    assert!(is_orphan_temp_name(name), "{name}");

    let already_hidden = hidden_temp_sibling(Path::new("/tmp/.staged"));
    let hidden_name = already_hidden.file_name().unwrap().to_str().unwrap();
    assert!(hidden_name.starts_with(".staged.tmp."), "{hidden_name}");
    assert!(is_orphan_temp_name(hidden_name), "{hidden_name}");

    let bare = hidden_temp_sibling(Path::new("single_dir"));
    assert_eq!(bare.parent(), Some(Path::new("")));
    let bare_name = bare.file_name().unwrap().to_str().unwrap();
    assert!(bare_name.starts_with(".single_dir.tmp."), "{bare_name}");
    assert!(is_orphan_temp_name(bare_name), "{bare_name}");

    let dir = tempdir().unwrap();
    let occupied = dir.path().join("occupied");
    std::fs::write(&occupied, b"file").unwrap();
    let err = create_dir_all_mode(&occupied, 0o755).unwrap_err();
    assert!(
        matches!(
            err,
            AtomicErr::Io { ref source, .. } if source.kind() == io::ErrorKind::AlreadyExists
        ),
        "expected AlreadyExists when regular file occupies directory path, got {err:?}"
    );
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("occupied")]);
}

#[test]
fn append_record_bytes_rejects_dangling_symlink() {
    let dir = tempdir().unwrap();
    let missing_target = dir.path().join("target.jsonl");
    let link = dir.path().join("link.jsonl");
    std::os::unix::fs::symlink(&missing_target, &link).unwrap();

    let before = testkit::fsync_count();
    let err = append_record_bytes(&link, b"line\n").unwrap_err();
    assert!(
        matches!(
            err,
            AtomicErr::Io { ref source, .. } if source.kind() == io::ErrorKind::NotFound
        ),
        "expected NotFound on dangling symlink, got {err:?}"
    );
    assert!(!missing_target.exists());
    assert_eq!(testkit::fsync_count(), before);
}

#[test]
fn append_record_bytes_retries_when_target_is_unlinked_during_open() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let dir = tempdir().unwrap();
    let path = dir.path().join("churn.jsonl");
    let done = Arc::new(AtomicBool::new(false));
    let unlinker_done = done.clone();
    let unlinker_path = path.clone();
    let unlinker = std::thread::spawn(move || {
        while !unlinker_done.load(Ordering::Relaxed) {
            let _ = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&unlinker_path);
            let _ = std::fs::remove_file(&unlinker_path);
        }
    });

    let mut failure = None;
    for _ in 0..4000 {
        if let Err(err) = open_append_file(&path, Some(0o600)) {
            failure = Some(err);
            break;
        }
    }
    if failure.is_none() {
        for _ in 0..50 {
            if let Err(err) = append_record_bytes(&path, b"line\n") {
                failure = Some(err);
                break;
            }
        }
    }
    done.store(true, Ordering::Relaxed);
    unlinker.join().unwrap();
    assert!(
        failure.is_none(),
        "spurious append open error under unlink race: {failure:?}"
    );
}

#[test]
fn create_temp_file_refuses_existing_file_and_symlink() {
    let dir = tempdir().unwrap();
    let existing = dir.path().join("existing.tmp");
    std::fs::write(&existing, b"keep").unwrap();
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644)).unwrap();

    let err = create_temp_file(&existing, Some(0o600)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
    assert_eq!(
        std::fs::metadata(&existing).unwrap().permissions().mode() & 0o777,
        0o644
    );

    let victim = dir.path().join("victim");
    std::fs::write(&victim, b"victim").unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o644)).unwrap();
    let link = dir.path().join("link.tmp");
    std::os::unix::fs::symlink(&victim, &link).unwrap();

    let err = create_temp_file(&link, Some(0o600)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&victim).unwrap(), b"victim");
    assert_eq!(
        std::fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
        0o644
    );
}

#[test]
fn json_flush_io_error_maps_to_atomic_io_not_json() {
    if std::env::var_os("RIMZ_TEST_JSON_FLUSH_IO").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "disk::atomic::tests::json_flush_io_error_maps_to_atomic_io_not_json",
                "--nocapture",
            ])
            .env("RIMZ_TEST_JSON_FLUSH_IO", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    struct RestoreFsize {
        soft: nix::libc::rlim_t,
        hard: nix::libc::rlim_t,
    }

    impl Drop for RestoreFsize {
        fn drop(&mut self) {
            let _ = nix::sys::resource::setrlimit(
                nix::sys::resource::Resource::RLIMIT_FSIZE,
                self.soft,
                self.hard,
            );
        }
    }

    signal_hook::flag::register(
        signal_hook::consts::SIGXFSZ,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
    )
    .unwrap();
    let dir = tempdir().unwrap();
    let (soft, hard) =
        nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_FSIZE).unwrap();
    let restore = RestoreFsize { soft, hard };
    nix::sys::resource::setrlimit(
        nix::sys::resource::Resource::RLIMIT_FSIZE,
        4096.min(hard),
        hard,
    )
    .unwrap();

    let payload = vec!["x".repeat(64); 512];

    let target = dir.path().join("large.json");
    let err = write_temp_then_rename(&target, &payload).unwrap_err();
    assert!(
        matches!(err, AtomicErr::Io { .. }),
        "expected AtomicErr::Io from write_temp_then_rename, got {err:?}"
    );

    let checkpoint = dir.path().join("checkpoint.json");
    let err = write_checkpoint(&checkpoint, &payload).unwrap_err();
    assert!(
        matches!(err, AtomicErr::Io { .. }),
        "expected AtomicErr::Io from write_checkpoint, got {err:?}"
    );

    drop(restore);
    dir.close().unwrap();
}

#[test]
fn json_serialize_error_stays_atomic_json() {
    struct FailingJson;

    impl serde::Serialize for FailingJson {
        fn serialize<S>(&self, _serializer: S) -> std::result::Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            Err(serde::ser::Error::custom("cannot serialize"))
        }
    }

    let dir = tempdir().unwrap();
    let target = dir.path().join("broken.json");
    let err = write_temp_then_rename(&target, &FailingJson).unwrap_err();
    assert!(
        matches!(err, AtomicErr::Json(_)),
        "expected AtomicErr::Json from write_temp_then_rename, got {err:?}"
    );

    let checkpoint = dir.path().join("checkpoint.json");
    let err = write_checkpoint(&checkpoint, &FailingJson).unwrap_err();
    assert!(
        matches!(err, AtomicErr::Json(_)),
        "expected AtomicErr::Json from write_checkpoint, got {err:?}"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn write_bytes_new_mode_publishes_single_link_without_leftovers() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempdir().unwrap();
    let path = dir.path().join("record.jsonl");
    let before = testkit::fsync_count();
    write_bytes_new_mode(&path, b"first\n", 0o640).unwrap();
    assert_eq!(testkit::fsync_count() - before, 2);
    assert_eq!(std::fs::read(&path).unwrap(), b"first\n");
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o640);
    assert_eq!(meta.nlink(), 1);
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("record.jsonl")]);

    let err = write_bytes_new_mode(&path, b"second\n", 0o640).unwrap_err();
    assert!(
        matches!(err, AtomicErr::Exists { path: ref existing } if existing == &path),
        "expected AtomicErr::Exists on second publish, got {err:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"first\n");
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("record.jsonl")]);
}
