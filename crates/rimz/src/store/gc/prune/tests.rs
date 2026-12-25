use super::*;
use crate::StatePaths;
use crate::ids::WorkspaceDirName;
use tempfile::tempdir;

#[test]
fn flat_history_does_not_retain_an_unreadable_room() {
    let home = tempdir().unwrap();
    let room = home.path().join("legacy");
    for record in [None, Some("broken"), Some(r#"{"layout":2}"#)] {
        fs::create_dir_all(&room).unwrap();
        fs::write(room.join("events.log.jsonl"), b"history").unwrap();
        if let Some(record) = record {
            fs::write(room.join("workspace.json"), record).unwrap();
        }
        let report = prune_dead_workspaces_under(
            home.path(),
            &home.path().join("runtime"),
            &home.path().join("empty"),
            false,
        )
        .unwrap();
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.removed[0].reason, PruneReason::AbandonedScaffold);
        assert!(report.retained_unreadable.is_empty());
        assert!(!room.exists());
    }
}

#[test]
fn legacy_room_is_pruned_with_its_runtime_tree() {
    let home = tempdir().unwrap();
    let runtime = tempdir().unwrap();
    let room = home.path().join("old-abcd");
    let runtime_room = runtime.path().join("old-abcd");
    fs::create_dir_all(&runtime_room).unwrap();
    fs::create_dir_all(&room).unwrap();
    fs::write(room.join("workspace.json"), br#"{"workspace_id":"old"}"#).unwrap();
    assert!(matches!(
        classify_workspace(&room),
        Verdict::Remove(PruneReason::IncompatibleLayout, _, _)
    ));
    let report = prune_dead_workspaces_under(
        home.path(),
        runtime.path(),
        &home.path().join("empty"),
        false,
    )
    .unwrap();
    assert_eq!(report.removed.len(), 1);
    assert_eq!(report.removed[0].reason, PruneReason::IncompatibleLayout);
    assert!(report.retained_unreadable.is_empty());
    assert!(!room.exists());
    assert!(!runtime_room.exists());
}

#[test]
fn prune_reaps_dead_roots_and_scaffolds_but_keeps_history() {
    let temp = tempdir().unwrap();
    let workspaces = crate::disk::paths::workspaces_dir_under(temp.path());
    let runtime = temp.path().join("runtime/rimz/ws");
    fs::create_dir_all(&workspaces).unwrap();

    let alive_root = temp.path().join("alive");
    fs::create_dir_all(&alive_root).unwrap();
    let alive_id = WorkspaceId::from_project_root(&alive_root);
    write_record(&workspaces.join("alive-abcd"), &alive_id, &alive_root);

    let gone_root = temp.path().join("gone");
    let gone_id = WorkspaceId::from_project_root(&gone_root);
    write_record(&workspaces.join("gone-abcd"), &gone_id, &gone_root);
    fs::create_dir_all(runtime.join("gone-abcd")).unwrap();

    let scaffold = StatePaths::under_named(
        WorkspaceId::from_project_root(&temp.path().join("unfinished")),
        WorkspaceDirName::parse("unfinished-abcd").unwrap(),
        temp.path(),
    );
    scaffold.ensure_dirs().unwrap();
    fs::create_dir_all(scaffold.workspace_lock.parent().unwrap()).unwrap();
    let scaffold_dir = scaffold.root;

    let history_dir = workspaces.join("history");
    let history = StatePaths::history_paths(&history_dir);
    fs::create_dir_all(history.events_log.parent().unwrap()).unwrap();
    fs::write(history_dir.join("workspace.json"), b"{ not json").unwrap();
    fs::write(&history.events_log, b"{}\n").unwrap();

    let report =
        prune_dead_workspaces_under(&workspaces, &runtime, &temp.path().join("empty"), false)
            .unwrap();

    assert_eq!(report.kept, 1, "alive workspace kept");
    assert_eq!(report.removed.len(), 2, "dead root + scaffold removed");
    assert_eq!(report.retained_unreadable.len(), 1, "history dir retained");
    let reasons: Vec<_> = report.removed.iter().map(|r| r.reason).collect();
    assert!(reasons.contains(&PruneReason::ProjectRootGone));
    assert!(reasons.contains(&PruneReason::AbandonedScaffold));
    assert!(
        report
            .removed
            .iter()
            .find(|removed| removed.reason == PruneReason::ProjectRootGone)
            .is_some_and(|removed| removed.bytes > 0),
        "dead-root removal reports reclaimed bytes"
    );

    assert!(workspaces.join("alive-abcd").exists());
    assert!(!workspaces.join("gone-abcd").exists());
    assert!(!runtime.join("gone-abcd").exists(), "runtime dir reaped");
    assert_eq!(
        report
            .removed
            .iter()
            .find(|row| row.reason == PruneReason::ProjectRootGone)
            .unwrap()
            .workspace_id,
        Some(gone_id)
    );
    assert_eq!(
        report
            .removed
            .iter()
            .find(|row| row.reason == PruneReason::AbandonedScaffold)
            .unwrap()
            .dir_name,
        "unfinished-abcd"
    );
    assert_eq!(report.retained_unreadable[0].0, "history");
    assert!(!scaffold_dir.exists());
    assert!(history_dir.exists(), "history retained");
}

#[test]
fn prune_dead_workspaces_dry_run_reports_without_removing() {
    let temp = tempdir().unwrap();
    let workspaces = crate::disk::paths::workspaces_dir_under(temp.path());
    let runtime = temp.path().join("runtime/rimz/ws");
    fs::create_dir_all(&workspaces).unwrap();

    let gone_root = temp.path().join("gone");
    let gone_id = WorkspaceId::from_project_root(&gone_root);
    let gone_dir = workspaces.join("gone-abcd");
    write_record(&gone_dir, &gone_id, &gone_root);
    fs::create_dir_all(runtime.join("gone-abcd")).unwrap();

    let report =
        prune_dead_workspaces_under(&workspaces, &runtime, &temp.path().join("empty"), true)
            .unwrap();

    assert_eq!(report.removed.len(), 1);
    assert!(report.removed[0].bytes > 0);
    assert!(gone_dir.exists(), "dry-run keeps workspace dir");
    assert!(
        runtime.join("gone-abcd").exists(),
        "dry-run keeps runtime dir"
    );
}

#[cfg(unix)]
#[test]
fn an_undeletable_workspace_spares_other_workspaces_and_attempts_both_removals() {
    use std::os::unix::fs::PermissionsExt;

    for locked_state in [true, false] {
        let temp = tempdir().unwrap();
        let workspaces = temp.path().join("ws");
        let runtime = temp.path().join("runtime");
        let alive_root = temp.path().join("alive");
        fs::create_dir(&alive_root).unwrap();
        write_record(
            &workspaces.join("alive-abcd"),
            &WorkspaceId::from_project_root(&alive_root),
            &alive_root,
        );
        let gone_root = temp.path().join("gone");
        for name in ["bad-abcd", "good-abcd"] {
            write_record(
                &workspaces.join(name),
                &WorkspaceId::from_project_root(&gone_root),
                &gone_root,
            );
            fs::create_dir_all(runtime.join(name)).unwrap();
        }
        let bad = workspaces.join("bad-abcd");
        let bad_runtime = runtime.join("bad-abcd");
        let locked_root = if locked_state { &bad } else { &bad_runtime };
        let locked = bad.join("tmp/pkg");
        let events_log = crate::StatePaths::history_paths(&bad).events_log;
        fs::create_dir_all(events_log.parent().unwrap()).unwrap();
        fs::write(&events_log, b"").unwrap();
        if locked_state {
            fs::create_dir_all(&locked).unwrap();
            fs::write(locked.join("file"), b"cached").unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
        } else {
            fs::remove_dir_all(&bad_runtime).unwrap();
            fs::write(&bad_runtime, b"not a directory").unwrap();
        }

        let result =
            prune_dead_workspaces_under(&workspaces, &runtime, &temp.path().join("empty"), false);
        let survived = !locked_state || locked.exists();
        if !locked_state {
            assert!(bad_runtime.is_file());
        } else if survived {
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let report = result.expect("one failed removal must not abort the prune");
        let good = report
            .removed
            .iter()
            .find(|row| row.dir_name == "good-abcd")
            .unwrap();
        assert_eq!(good.reason, PruneReason::ProjectRootGone);
        assert!(!workspaces.join("good-abcd").exists());
        assert!(!runtime.join("good-abcd").exists());
        assert_eq!(report.kept, 1);
        assert!(workspaces.join("alive-abcd").exists());
        assert!(!if locked_state { &bad_runtime } else { &bad }.exists());
        if survived {
            assert_eq!(report.failed.len(), 1);
            assert_eq!(report.failed[0].dir_name, "bad-abcd");
            assert!(
                report.failed[0]
                    .error
                    .contains(&locked_root.display().to_string())
            );
            assert_eq!(report.removed.len(), 1);
            assert_eq!(report.bytes_removed(), good.bytes);
        }
        if survived && locked_state {
            let retry = prune_dead_workspaces_under(
                &workspaces,
                &runtime,
                &temp.path().join("empty"),
                false,
            )
            .unwrap();
            assert!(retry.failed.is_empty(), "{retry:?}");
            assert!(retry.retained_unreadable.is_empty(), "{retry:?}");
            assert!(retry.removed.iter().any(|row| row.dir_name == "bad-abcd"));
            assert!(!bad.exists() && !bad_runtime.exists());
        }
        if !survived {
            assert!(report.failed.is_empty());
            assert!(report.removed.iter().any(|row| row.dir_name == "bad-abcd"));
        }
    }
}

#[test]
fn orphan_empty_trees_preview_and_apply_with_or_without_a_store() {
    for has_store in [false, true] {
        let home = tempdir().unwrap();
        let workspaces = home.path().join("ws");
        let empty = home.path().join("empty");
        if has_store {
            fs::create_dir_all(workspaces.join("gone-abcd")).unwrap();
        }
        let agent = empty.join("gone-abcd/otter");
        write_empty_agent(&agent, true);
        let run = |dry_run| {
            prune_dead_workspaces_under(&workspaces, &home.path().join("runtime"), &empty, dry_run)
                .unwrap()
        };
        let preview = run(true);
        assert_eq!(preview.empty_dirs.len(), 1);
        assert_eq!(preview.empty_dirs[0].files_removed, 1);
        assert_eq!(preview.empty_dirs[0].agent_dirs_kept, 0);
        assert!(preview.empty_dirs[0].bytes > 0);
        assert!(agent.join("file").exists());
        let applied = run(false);
        assert_eq!(preview, applied);
        assert!(!agent.parent().unwrap().exists());
        assert_eq!(
            applied.bytes_removed(),
            applied.removed.iter().map(|row| row.bytes).sum::<u64>() + applied.empty_dirs[0].bytes
        );
    }
}

#[test]
fn orphan_empty_trees_keep_recent_agents_unknown_entries_and_existing_rooms() {
    let home = tempdir().unwrap();
    let workspaces = home.path().join("ws");
    let empty = home.path().join("empty");
    let root = home.path().join("project");
    fs::create_dir_all(&root).unwrap();
    write_record(
        &workspaces.join("alive-abcd"),
        &WorkspaceId::from_project_root(&root),
        &root,
    );
    let retained = workspaces.join("retained-abcd");
    let history = StatePaths::history_paths(&retained);
    fs::create_dir_all(history.events_log.parent().unwrap()).unwrap();
    fs::write(history.events_log, b"history").unwrap();
    for name in [
        "alive-abcd",
        "retained-abcd",
        "invalid.name",
        "orphan-abcd",
        "unknown-abcd",
    ] {
        write_empty_agent(&empty.join(name).join("old"), true);
    }
    let recent = empty.join("orphan-abcd/recent");
    write_empty_agent(&recent, false);
    let unknown = empty.join("unknown-abcd/notes");
    fs::write(&unknown, b"user file").unwrap();
    let run = |dry_run| {
        prune_dead_workspaces_under(&workspaces, &home.path().join("runtime"), &empty, dry_run)
            .unwrap()
    };
    let preview = run(true);
    assert_eq!(
        preview
            .empty_dirs
            .iter()
            .map(|row| row.dir_name.as_str())
            .collect::<Vec<_>>(),
        ["orphan-abcd", "unknown-abcd"]
    );
    assert_eq!(preview.empty_dirs[0].agent_dirs_kept, 1);
    let applied = run(false);
    assert_eq!(preview, applied);
    assert!(recent.join("file").exists());
    assert!(!empty.join("orphan-abcd/old").exists());
    assert!(unknown.exists());
    for name in ["alive-abcd", "retained-abcd", "invalid.name"] {
        assert!(empty.join(name).join("old/file").exists());
    }
}

#[cfg(unix)]
#[test]
fn orphan_empty_trees_do_not_follow_symlinks() {
    use std::os::unix::fs::symlink;
    for level in ["root", "room", "agent"] {
        let home = tempdir().unwrap();
        let empty = home.path().join("empty");
        let target = home.path().join("target");
        let target_agent = if level == "root" {
            target.join("room-abcd/old")
        } else {
            target.join("old")
        };
        write_empty_agent(&target_agent, true);
        let link = match level {
            "root" => empty.clone(),
            "room" => empty.join("linked-abcd"),
            _ => empty.join("linked-abcd/linked"),
        };
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&target, &link).unwrap();
        let run = |dry_run| {
            prune_dead_workspaces_under(
                &home.path().join("ws"),
                &home.path().join("runtime"),
                &empty,
                dry_run,
            )
            .unwrap()
        };
        if level == "root" {
            assert!(run(false).empty_dirs.is_empty());
            fs::remove_file(&link).unwrap();
            fs::create_dir(&empty).unwrap();
        }
        write_empty_agent(&empty.join("orphan-abcd/old"), true);
        let preview = run(true);
        assert!(preview.empty_dirs.iter().any(|row| row.files_removed == 1));
        assert_eq!(preview, run(false));
        assert!(target_agent.join("file").exists());
        if level != "root" {
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn an_undeletable_orphan_tree_spares_the_workspace_report_and_other_trees() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempdir().unwrap();
    let workspaces = temp.path().join("ws");
    let empty = temp.path().join("empty");
    let gone_root = temp.path().join("gone-project");
    write_record(
        &workspaces.join("gone-abcd"),
        &WorkspaceId::from_project_root(&gone_root),
        &gone_root,
    );
    let locked = empty.join("bad-abcd/otter/pkg");
    fs::create_dir_all(locked.join("mod")).unwrap();
    fs::write(locked.join("mod/file"), b"cached").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    write_empty_agent(&empty.join("bad-abcd/otter"), true);
    write_empty_agent(&empty.join("good-abcd/otter"), true);

    let result =
        prune_dead_workspaces_under(&workspaces, &temp.path().join("runtime"), &empty, false);
    if locked.exists() {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let report = result.unwrap();
    assert_eq!(report.removed.len(), 1);
    assert_eq!(report.removed[0].dir_name, "gone-abcd");
    assert!(
        report
            .empty_dirs
            .iter()
            .any(|tree| tree.dir_name == "good-abcd" && tree.files_removed == 1)
    );
    assert!(!empty.join("good-abcd").exists());
}

#[test]
fn orphan_empty_tree_bytes_are_in_the_prune_total() {
    let report = WorkspacePruneReport {
        empty_dirs: vec![OrphanEmptyTree {
            dir_name: "gone-abcd".into(),
            files_removed: 1,
            bytes: 42,
            agent_dirs_kept: 0,
        }],
        ..WorkspacePruneReport::default()
    };
    assert_eq!(report.bytes_removed(), 42);
}

#[cfg(unix)]
#[test]
fn prune_dead_workspaces_does_not_follow_symlinks_under_ws() {
    let temp = tempfile::tempdir().unwrap();
    let ws = temp.path().join("ws");
    let runtime = temp.path().join("runtime");
    let empty = temp.path().join("empty");
    let target = temp.path().join("target-dir");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&target).unwrap();
    let kept = target.join("important.txt");
    fs::write(&kept, b"do not delete").unwrap();
    let link = ws.join("linked-abcd");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    let report = prune_dead_workspaces_under(&ws, &runtime, &empty, false).unwrap();
    assert!(report.removed.is_empty(), "{report:?}");
    assert!(report.failed.is_empty(), "{report:?}");
    assert!(kept.exists(), "prune must not follow symlinks under ws/");
    assert!(fs::symlink_metadata(&link).is_ok());
}

fn write_empty_agent(path: &Path, old: bool) {
    fs::create_dir_all(path).unwrap();
    fs::write(path.join("file"), b"agent output").unwrap();
    if old {
        fs::File::open(path)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86_400))
            .unwrap();
    }
}

fn write_record(dir: &Path, id: &WorkspaceId, project_root: &Path) {
    use crate::workspace::record::WorkspaceRecord;
    fs::create_dir_all(dir).unwrap();
    let record = WorkspaceRecord {
        layout: 2,
        workspace_id: id.clone(),
        project_root: project_root.to_path_buf(),
        worktree_root: None,
        session_name: "rimz-test".to_owned(),
        root_class: crate::workspace::RootClass::Repo,
        rimz_bin: None,
        rimz_build: None,
        host_pid_ns: None,
        pins: Default::default(),
        remote_control_off: Default::default(),
        agent_shell: None,
        terminal_path: None,
        skipped: Vec::new(),
        updated_at: jiff::Timestamp::now(),
    };
    fs::write(
        dir.join("workspace.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
}
