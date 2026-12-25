use super::*;
use std::fs;
use std::time::{Duration, SystemTime};

#[test]
fn never_swept_tracks_state_classes_and_team_notes_retention() {
    let classes = Class::STATE.into_iter().chain(Class::RUNTIME);
    let actual: Vec<_> = classes
        .map(|class| {
            (
                class,
                never_swept(class, HistoryRetention::Forever),
                never_swept(
                    class,
                    HistoryRetention::Duration(Duration::from_secs(86_400)),
                ),
            )
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            (Class::Log, false, false),
            (Class::Records, false, false),
            (Class::Audit, false, false),
            (Class::Cache, true, true),
            (Class::Owned, false, false),
            (Class::Tmp, false, false),
            (Class::Shared, true, true),
            (Class::TeamNotes, true, false),
            (Class::Out, false, false),
            (Class::Locks, false, false),
            (Class::Sock, false, false),
            (Class::Live, false, false),
            (Class::Lanes, false, false),
            (Class::Snapshots, false, false),
        ]
    );
}

#[test]
fn never_swept_classes_keep_stale_entries_under_default_sweep() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let classes: Vec<_> = Class::STATE
        .into_iter()
        .filter(|class| never_swept(*class, HistoryRetention::Forever))
        .collect();
    assert_eq!(classes, [Class::Cache, Class::Shared, Class::TeamNotes]);
    let old = SystemTime::now() - Duration::from_secs(365 * 86_400);
    let files: Vec<_> = classes
        .into_iter()
        .map(|class| {
            let dir = class.path_under(&paths.root).join("stale-run");
            fs::create_dir_all(&dir).unwrap();
            let file = dir.join("keep");
            fs::write(&file, "keep").unwrap();
            for path in [&file, &dir] {
                fs::File::open(path).unwrap().set_modified(old).unwrap();
            }
            file
        })
        .collect();
    collect_state(
        &paths,
        GcPolicy {
            older_than: retention::DEFAULT_OLDER_THAN,
            tmp_grace: retention::DEFAULT_TMP_GRACE,
            transcript_retention: HistoryRetention::Forever,
            team_notes_retention: HistoryRetention::Forever,
            team_notes_open: |_| false,
        },
        false,
        &|_| Ok(false),
        &|_| temp_owner,
    )
    .unwrap();
    let survivors: Vec<_> = files.iter().map(|file| file.exists()).collect();
    assert_eq!(survivors, [true, true, true], "{files:?}");
}

#[test]
fn notes_sweep_keeps_open_and_unreadable_runs_in_both_layouts_and_prunes_empty_dates() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let old = SystemTime::now() - Duration::from_secs(60);
    let mut runs = Vec::new();
    for layout in ["", "20261107"] {
        for name in ["open", "closed", "broken"] {
            let run = paths.team_notes_dir.join(layout).join(name);
            fs::create_dir_all(&run).unwrap();
            let manifest = run.join("run.json");
            let bytes = if name == "broken" {
                b"not json".as_slice()
            } else {
                br#"{"version":1,"team":"forge","created_at":"2026-11-07T00:00:00Z","checkout":"/repo"}"#
            };
            fs::write(&manifest, bytes).unwrap();
            for path in [&manifest, &run] {
                fs::File::open(path).unwrap().set_modified(old).unwrap();
            }
            runs.push(run);
        }
    }
    let empty = paths.team_notes_dir.join("20261108");
    fs::create_dir(&empty).unwrap();
    collect_team_notes(
        &paths,
        HistoryRetention::Duration(Duration::from_secs(1)),
        &mut Sweep::new(false),
        &mut newest_entry_modified,
        &|run| run.file_name().unwrap() == "open",
    )
    .unwrap();
    let actual: Vec<_> = runs
        .iter()
        .chain([&empty])
        .map(|run| run.exists())
        .collect();
    assert_eq!(actual, [true, false, true, true, false, true, false]);
}

#[test]
fn team_notes_walk_ignores_disappeared_entries() {
    let temp = tempfile::tempdir().unwrap();
    assert!(
        newest_entry_modified(&temp.path().join("renamed-away.tmp")).is_ok(),
        "a disappearing atomic temp sibling must not abort the sweep"
    );
}

#[test]
fn forever_team_notes_reports_bytes_without_reading_a_run() {
    let home = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(home.path(), home.path()).unwrap();
    fs::create_dir_all(paths.team_notes_dir.join("20261107/run")).unwrap();
    fs::write(paths.team_notes_dir.join("kept.md"), "working memory").unwrap();
    let bytes = collect_team_notes(
        &paths,
        HistoryRetention::Forever,
        &mut Sweep::new(false),
        &mut |run| panic!("forever retention read {run:?}"),
        &|run| panic!("forever retention locked {run:?}"),
    );
    assert!(
        bytes.is_ok_and(|bytes| bytes == "working memory".len() as u64),
        "forever retention must measure notes without reading a run or taking its lock"
    );
}

#[test]
fn team_notes_checks_and_removal_hold_the_checkout_board_lock() {
    use crate::{disk::lock::WorkspaceLock, store::notes};

    let home = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::for_project_root_under(home.path(), home.path()).unwrap();
    let relative =
        notes::allocate(&paths, "forge", None, home.path(), jiff::Timestamp::now()).unwrap();
    let run = paths.team_notes_dir.join(&relative);
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    for path in [&run, &run.join("run.json")] {
        fs::File::open(path).unwrap().set_modified(old).unwrap();
    }
    let runtime = crate::RuntimePaths::for_state(&paths).unwrap();
    let lock = runtime.board_lock(home.path());
    let checks = std::cell::RefCell::new(Vec::new());
    collect_team_notes(
        &paths,
        HistoryRetention::Duration(Duration::from_secs(1)),
        &mut Sweep::new(false),
        &mut newest_entry_modified,
        &|_| {
            checks
                .borrow_mut()
                .push(WorkspaceLock::try_acquire(&lock).unwrap().is_none());
            false
        },
    )
    .unwrap();
    assert_eq!(
        *checks.borrow(),
        [true, true],
        "GC must exclude board writers at each closed check"
    );
    assert!(!run.exists());
    assert!(WorkspaceLock::try_acquire(&lock).unwrap().is_some());
}

#[test]
fn team_notes_sweep_keeps_a_run_written_after_the_first_expiry_read() {
    for dry_run in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::StatePaths::under(
            crate::WorkspaceId::from_project_root(temp.path()),
            temp.path(),
        )
        .unwrap();
        let run = paths.team_notes_dir.join("active");
        fs::create_dir_all(&run).unwrap();
        let board = run.join("blackboard.md");
        fs::write(&board, "old").unwrap();
        let manifest = run.join("run.json");
        let record = br#"{"version":1,"team":"forge","created_at":"2026-11-07T00:00:00Z","checkout":"/repo"}"#;
        fs::write(&manifest, record).unwrap();
        let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
        for path in [&board, &manifest, &run] {
            fs::File::open(path).unwrap().set_modified(old).unwrap();
        }
        let mut reads = 0;
        let mut newest = |_: &Path| {
            let modified = fs::metadata(&board).unwrap().modified().unwrap();
            reads += 1;
            if reads == 1 {
                fs::write(&board, "new").unwrap();
            }
            Ok(Some(modified))
        };
        let mut sweep = Sweep::new(dry_run);
        let bytes = collect_team_notes(
            &paths,
            HistoryRetention::Duration(Duration::from_secs(86_400)),
            &mut sweep,
            &mut newest,
            &|_| false,
        )
        .unwrap();
        assert!(
            board.exists(),
            "a write after the expiry read must keep the run"
        );
        assert_eq!(sweep.tally().files_removed, 0);
        assert_eq!(bytes, 3 + record.len() as u64);
        assert_eq!(reads, 2, "expiry must be read again at removal");
    }
}

fn temp_owner(agent: &crate::agents::AgentState) -> Option<String> {
    match agent.name.as_deref() {
        Some("child") => Some("parent".to_owned()),
        _ => agent.name.clone(),
    }
}

#[test]
fn empty_dir_gc_does_not_follow_parent_symlinks() {
    for machine_level in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::StatePaths::under(
            crate::WorkspaceId::from_project_root(temp.path()),
            temp.path(),
        )
        .unwrap();
        let target = temp.path().join("elsewhere");
        let foreign = if machine_level {
            target.join(paths.dir_name.as_str()).join("saved")
        } else {
            target.join("saved")
        };
        fs::create_dir_all(&foreign).unwrap();
        fs::write(foreign.join("report"), "keep").unwrap();
        fs::File::open(&foreign)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400))
            .unwrap();
        let link = if machine_level {
            paths.empty_dir_root()
        } else {
            paths.empty_room_dir()
        };
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, link).unwrap();
        collect_empty(&paths, &Vec::new().into(), &mut Sweep::new(false)).unwrap();
        assert!(
            foreign.join("report").exists(),
            "GC must not follow a symlinked empty-dir parent"
        );
    }
}

#[test]
fn empty_dirs_wait_for_record_pruning_and_use_cwd_not_handle() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    fs::create_dir(&home).unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&home, &link).unwrap();
    let paths = crate::StatePaths::under(crate::WorkspaceId::from_project_root(temp.path()), &link)
        .unwrap();
    let dir = home
        .join("empty")
        .join(paths.dir_name.as_str())
        .join("original-name");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("report"), "saved").unwrap();
    fs::File::open(&dir)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400))
        .unwrap();
    let now = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let mut retained = crate::testkit::agent_state("claude", "ended", now);
    retained.name = Some("new-handle".into());
    retained.worktree_path = Some(dir.display().to_string());
    retained.ended_at = Some(now);
    collect_empty(&paths, &vec![retained].into(), &mut Sweep::new(false)).unwrap();
    assert!(dir.exists());
    let recent = dir.with_file_name("recent");
    fs::create_dir(&recent).unwrap();
    let mut preview = Sweep::new(true);
    collect_empty(&paths, &Vec::new().into(), &mut preview).unwrap();
    assert_eq!(preview.tally().files_removed, 1);
    assert!(dir.exists());
    let mut actual = Sweep::new(false);
    collect_empty(&paths, &Vec::new().into(), &mut actual).unwrap();
    assert_eq!(preview.tally(), actual.tally());
    assert!(!dir.exists());
    assert!(recent.exists() && dir.parent().unwrap().exists());
}

#[test]
fn output_sweep_does_not_hold_the_store_lock() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let reader = paths.out_reader_dir(Some("armer"));
    fs::create_dir_all(&reader).unwrap();
    let nested_lock = paths.lock_path("nested/free.lock");
    let held_path = paths.lock_path("sidebar-launch.lock");
    let held = crate::disk::lock::WorkspaceLock::acquire(&held_path).unwrap();
    drop(crate::disk::lock::WorkspaceLock::acquire(&nested_lock).unwrap());
    let output = reader.join("wait-old.output");
    fs::File::create(&output)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400))
        .unwrap();
    collect_state(
        &paths,
        GcPolicy {
            older_than: retention::DEFAULT_OLDER_THAN,
            tmp_grace: retention::DEFAULT_TMP_GRACE,
            transcript_retention: HistoryRetention::Forever,
            team_notes_retention: HistoryRetention::Forever,
            team_notes_open: |_| false,
        },
        false,
        &|_| {
            assert!(
                crate::disk::lock::WorkspaceLock::try_acquire(&paths.workspace_lock)
                    .unwrap()
                    .is_some(),
                "a hook writer can acquire the store lock during output collection"
            );
            Ok(false)
        },
        &|_| temp_owner,
    )
    .unwrap();
    assert!(!output.exists());
    assert!(
        !paths.workspace_lock.exists(),
        "idle workspace lock has no exemption"
    );
    assert!(!nested_lock.exists(), "nested room locks are swept too");
    assert!(held_path.exists(), "busy state lock survives");
    drop(held);
}

#[test]
fn out_files_keep_recent_live_and_recorded_owners_and_preview_expiry() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let reader = paths.out_reader_dir(Some("parent"));
    let emptied = paths.out_reader_dir(Some("gone"));
    fs::create_dir_all(&reader).unwrap();
    fs::create_dir_all(&emptied).unwrap();
    let file = |dir: &Path, name: &str, aged: bool| {
        let path = dir.join(name);
        let file = fs::File::create(&path).unwrap();
        if aged {
            file.set_modified(old).unwrap();
        }
        path
    };
    let sidecar = |dir: &Path, name: &str, filename: &str, aged: bool| {
        fs::create_dir_all(dir.join(name)).unwrap();
        file(&dir.join(name), filename, aged)
    };
    let fresh_verdict_output = file(&reader, "shell-verdict-fresh.output", true);
    let fresh_verdict = sidecar(&reader, "shell-verdict-fresh", "verdict.json", false);
    let kept = [
        file(&reader, "wait-recent.output", false),
        file(&reader, "wait-live.output", true),
        file(&reader, "shell-live.output", true),
        file(&reader, "fresh.output", false),
        file(&reader, "recorded.output", true),
        file(&reader, "recorded.2.output", true),
        file(&reader, "unrelated.txt", true),
        sidecar(&reader, "shell-live", "context.json", true),
        sidecar(&reader, "shell-live", "verdict.json", true),
        fresh_verdict_output.clone(),
        fresh_verdict.clone(),
    ];
    let removed = [
        file(&reader, "wait-old.output", true),
        file(&reader, "shell-old.output", true),
        file(&reader, "orphan.output", true),
        file(&emptied, "orphan.1234.output", true),
        sidecar(&reader, "shell-old", "context.json", true),
        sidecar(&reader, "shell-old", "verdict.json", true),
        sidecar(&reader, "wait-old", "verdict.json", true),
    ];
    let mut run = crate::store::run::RunRecord::new(
        paths.workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        String::new(),
        temp.path().to_owned(),
    );
    run.agent_name = Some("recorded".to_owned());
    run.status = crate::store::run::RunStatus::Completed;
    crate::store::run::write(&paths.runs_dir, &run).unwrap();
    let watcher = |name: &str| Ok(["wait-live", "shell-live"].contains(&name));
    let mut preview = Sweep::new(true);
    let mut preview_waits = 0;
    collect_out(&paths, &watcher, &mut preview, &mut preview_waits).unwrap();
    assert_eq!(preview.tally().files_removed, 7);
    assert_eq!(preview_waits, 2);
    assert_eq!(preview.tally().dirs_removed, 1);
    assert!(removed.iter().all(|path| path.exists()));
    let mut actual = Sweep::new(false);
    let mut actual_waits = 0;
    collect_out(&paths, &watcher, &mut actual, &mut actual_waits).unwrap();
    assert_eq!(
        (preview.tally(), preview_waits),
        (actual.tally(), actual_waits)
    );
    assert!(kept.iter().all(|path| path.exists()));
    assert!(removed.iter().all(|path| !path.exists()));
    assert!(!emptied.exists(), "an emptied reader dir goes");
    assert!(reader.exists());

    fs::File::open(&fresh_verdict)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let mut aged = Sweep::new(false);
    let mut aged_waits = 0;
    collect_out(&paths, &watcher, &mut aged, &mut aged_waits).unwrap();
    assert_eq!(aged_waits, 1);
    assert_eq!(aged.tally().files_removed, 2);
    assert!(!fresh_verdict_output.exists());
    assert!(!fresh_verdict.parent().unwrap().exists());
}

#[test]
fn tmp_units_follow_the_grace_rule_and_keep_the_unnamed_unit() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let old = SystemTime::now() - Duration::from_secs(25 * 3_600);
    let unit = |owner: Option<&str>| {
        let dir = paths.temp_unit_dir(owner);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("note"), b"temp").unwrap();
        fs::File::open(dir.join("note"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        fs::File::open(&dir).unwrap().set_modified(old).unwrap();
        dir
    };
    let (ended, live, orphan, unnamed) = (
        unit(Some("ended")),
        unit(Some("live")),
        unit(Some("orphan")),
        unit(None),
    );
    let upload = paths.ensure_upload_unit("19a2b3c4d5e-42").unwrap();
    fs::File::open(&upload).unwrap().set_modified(old).unwrap();
    let inventory =
        crate::store::gc::tmp_inventory(&paths, &Vec::new().into(), &temp_owner).unwrap();
    assert!(
        inventory
            .iter()
            .any(|unit| unit.path == upload && unit.hold == crate::store::gc::TmpHold::Unowned),
        "an upload unit is listed as unowned: {inventory:?}"
    );
    let recent = paths.temp_unit_dir(Some("recent"));
    fs::create_dir_all(&recent).unwrap();
    fs::File::open(&recent)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(2 * 3_600))
        .unwrap();
    let mut ended_row = crate::testkit::agent_state("claude", "ended", jiff::Timestamp::now());
    ended_row.name = Some("ended".to_owned());
    ended_row.ended_at = Some(jiff::Timestamp::try_from(old).unwrap());
    let mut live_row = ended_row.clone();
    live_row.name = Some("live".to_owned());
    live_row.runtime_owner = Some(crate::store::runtime::current_process_owner(
        crate::pane::RuntimeOwnerKind::Agent,
        "live",
    ));
    collect_tmp(
        &paths,
        &vec![ended_row, live_row].into(),
        retention::DEFAULT_TMP_GRACE,
        &temp_owner,
        &mut Sweep::new(false),
    )
    .unwrap();
    assert!(!ended.exists() && !orphan.exists());
    assert!(!upload.exists(), "an upload unit goes past the grace");
    assert!(live.exists(), "a live owner keeps its unit past the grace");
    assert!(unnamed.exists() && recent.exists());
}

#[test]
fn tmp_shared_unit_keeps_live_or_open_children() {
    for live in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::StatePaths::under(
            crate::WorkspaceId::from_project_root(temp.path()),
            temp.path(),
        )
        .unwrap();
        let dir = paths.temp_unit_dir(Some("parent"));
        fs::create_dir_all(&dir).unwrap();
        let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
        fs::File::open(&dir).unwrap().set_modified(old).unwrap();
        let mut parent = crate::testkit::agent_state("claude", "parent-id", jiff::Timestamp::now());
        parent.name = Some("parent".into());
        parent.ended_at = Some(old.try_into().unwrap());
        let mut child = crate::testkit::agent_state("claude", "child-id", jiff::Timestamp::now());
        child.name = Some("child".into());
        child.parent_agent_id = Some(parent.agent_id.clone());
        child.launch_depth = Some(1);
        if live {
            child.ended_at = parent.ended_at;
            child.runtime_owner = Some(crate::store::runtime::current_process_owner(
                crate::pane::RuntimeOwnerKind::Agent,
                "child",
            ));
        }
        collect_tmp(
            &paths,
            &vec![parent, child].into(),
            retention::DEFAULT_TMP_GRACE,
            &temp_owner,
            &mut Sweep::new(false),
        )
        .unwrap();
        assert!(
            dir.exists(),
            "child hold must keep the shared unit (live={live})"
        );
    }
}

#[cfg(unix)]
#[test]
fn tmp_errors_do_not_abort_other_units() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let blocked = paths.temp_unit_dir(Some("blocked"));
    let readable = blocked.join("nested");
    let unreadable = paths.temp_unit_dir(Some("unreadable"));
    let removable = paths.temp_unit_dir(Some("removable"));
    for dir in [&readable, &unreadable, &removable] {
        fs::create_dir_all(dir).unwrap();
        fs::File::open(dir).unwrap().set_modified(old).unwrap();
    }
    fs::write(readable.join("file"), b"blocked").unwrap();
    for dir in [&readable, &blocked] {
        fs::File::open(dir).unwrap().set_modified(old).unwrap();
    }
    fs::set_permissions(&readable, fs::Permissions::from_mode(0o500)).unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::write(readable.join("probe"), b"").is_ok() {
        return;
    }
    let result = collect_tmp(
        &paths,
        &Vec::new().into(),
        retention::DEFAULT_TMP_GRACE,
        &temp_owner,
        &mut Sweep::new(false),
    );
    fs::set_permissions(&readable, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        result.is_ok(),
        "one bad unit must not abort tmp: {result:?}"
    );
    assert!(!removable.exists());
    assert!(blocked.exists() && unreadable.exists());
}

#[test]
fn owned_units_and_terminal_runs_expire_together() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let orphan = paths.agents_dir.join("orphan");
    fs::create_dir_all(orphan.join("scratch")).unwrap();
    fs::write(orphan.join("scratch/note"), b"keep together").unwrap();
    fs::File::open(orphan.join("scratch"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    fs::File::open(&orphan).unwrap().set_modified(old).unwrap();
    let mut run = crate::store::run::RunRecord::new(
        paths.workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        String::new(),
        temp.path().to_owned(),
    );
    run.status = crate::store::run::RunStatus::Completed;
    crate::store::run::write(&paths.runs_dir, &run).unwrap();
    let terminal = paths.runs_dir.join(format!("{}.json", run.run_id));
    fs::File::open(&terminal)
        .unwrap()
        .set_modified(old)
        .unwrap();
    run.run_id = crate::ids::RunId::new();
    run.status = crate::store::run::RunStatus::Running;
    crate::store::run::write(&paths.runs_dir, &run).unwrap();
    let running = paths.runs_dir.join(format!("{}.json", run.run_id));
    fs::File::open(&running).unwrap().set_modified(old).unwrap();
    let mut preview = Sweep::new(true);
    collect_owned(&paths, &Vec::new().into(), &mut preview).unwrap();
    assert_eq!(preview.tally().files_removed, 2);
    assert!(orphan.exists() && terminal.exists() && running.exists());
    let mut actual = Sweep::new(false);
    collect_owned(&paths, &Vec::new().into(), &mut actual).unwrap();
    assert_eq!(preview.tally(), actual.tally());
    assert!(!orphan.exists() && !terminal.exists() && running.exists());
}

#[test]
fn a_call_record_goes_only_with_no_live_seat_and_no_deadline_to_come() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let now = jiff::Timestamp::now();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let past = jiff::Timestamp::try_from(old).unwrap();
    let to_come = now + Duration::from_secs(86_400);
    let mut live = crate::testkit::agent_state("claude", "live-seat", now);
    live.launch_id = Some("call-live".into());
    let mut revived = crate::testkit::agent_state("claude", "revived", now);
    revived.launch_id = Some("call-revived-later".into());
    revived.prior_launch_ids = vec!["call-revived".into()];
    let cases = [
        ("call-live", None, false, true, false),
        ("call-unclaimed", Some(past), false, true, true),
        ("call-to-come", Some(to_come), false, true, false),
        ("call-claimed", Some(past), true, true, true),
        ("call-ended", None, false, true, true),
        ("call-revived", None, false, true, true),
        ("call-fresh", None, false, false, false),
    ];
    for (launch, deadline, claimed, aged, _) in cases {
        let record = crate::store::call::CallRecord {
            launch_id: launch.into(),
            seats: vec![crate::store::call::Seat {
                kind: live.kind.clone(),
                launch_id: launch.into(),
            }],
            stay: true,
            answer_type: None,
            created_at: past,
            deadline,
            answer: None,
            asked: None,
            timed_out_at: claimed.then_some(past),
            rest_secs: None,
            rest_booked_at: None,
        };
        crate::store::call::create(&paths, &record).unwrap();
        if aged {
            let path = crate::store::call::call_path(&paths, &launch.into());
            fs::File::open(path).unwrap().set_modified(old).unwrap();
        }
    }
    collect_owned(&paths, &vec![live, revived].into(), &mut Sweep::new(false)).unwrap();
    let gone: Vec<_> = cases
        .iter()
        .map(|(launch, ..)| {
            let path = crate::store::call::call_path(&paths, &(*launch).into());
            (*launch, !path.exists())
        })
        .collect();
    let expected: Vec<_> = cases.iter().map(|case| (case.0, case.4)).collect();
    assert_eq!(gone, expected);
}

#[test]
fn owned_grace_uses_ended_at_but_a_live_owner_always_wins() {
    let now = SystemTime::now();
    let old = now - Duration::from_secs(8 * 86_400);
    let mut agent = crate::testkit::agent_state("claude", "ended", jiff::Timestamp::now());
    agent.ended_at = Some(jiff::Timestamp::try_from(old).unwrap());
    assert!(owned_expired(Some(&agent), old, now));
    assert!(!owned_expired(Some(&agent), now, now));
    agent.ended_at =
        Some(jiff::Timestamp::try_from(now - Duration::from_secs(6 * 86_400)).unwrap());
    assert!(!owned_expired(Some(&agent), old, now));
    agent.ended_at = Some(jiff::Timestamp::try_from(old).unwrap());
    agent.runtime_owner = Some(crate::store::runtime::current_process_owner(
        crate::pane::RuntimeOwnerKind::Agent,
        "ended",
    ));
    assert!(!owned_expired(Some(&agent), old, now));
    assert!(owned_expired(None, old, now));
    assert!(!owned_expired(None, now, now));
    agent.runtime_owner = None;
    agent.ended_at = None;
    assert!(!owned_expired(Some(&agent), old, now));
}

#[test]
fn script_run_homes_go_once_aged_and_ended_owing_nothing_or_recordless() {
    use crate::store::workflow_run::{Ended, Ending, Process, Record, Stop};
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let set_old = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();
    let ended = || {
        Some(Ended {
            ending: Ending::Canceled,
            at: jiff::Timestamp::UNIX_EPOCH,
            open: Vec::new(),
        })
    };
    let stop = Stop::Process {
        process: Process {
            pid: 7,
            start: None,
        },
    };
    let record = |ended, report, owed| {
        let mut record = Record::sample(crate::ids::WorkflowRunId::new(), Path::new("/checkout"));
        (record.ended, record.report, record.owed) = (ended, report, owed);
        serde_json::to_vec(&record).unwrap()
    };
    let wrong_version = br#"{"version": 999}"#.to_vec();
    let cases = vec![
        (None, Some(record(ended(), false, vec![])), true, true),
        (None, Some(record(ended(), false, vec![])), false, false),
        (None, Some(record(ended(), true, vec![])), true, false),
        (None, Some(record(ended(), false, vec![stop])), true, false),
        (None, Some(record(None, false, vec![])), true, false),
        (None, Some(wrong_version.clone()), true, false),
        (None, Some(wrong_version), false, false),
        (None, None, true, true),
        (Some(".wf_x.0190.staging"), None, true, true),
        (Some(".wf_y.0190.staging"), None, false, false),
    ];
    let homes: Vec<_> = cases
        .iter()
        .map(|(name, record, aged, _)| {
            let id = crate::ids::WorkflowRunId::new();
            let home = paths
                .workflow_runs_dir()
                .join(name.map_or_else(|| id.as_str().to_owned(), str::to_owned));
            fs::create_dir_all(home.join("files")).unwrap();
            if let Some(record) = record {
                let mut record: serde_json::Value = serde_json::from_slice(record).unwrap();
                if record.get("id").is_some() {
                    record["id"] = serde_json::json!(id);
                }
                fs::write(
                    home.join("record.json"),
                    serde_json::to_vec(&record).unwrap(),
                )
                .unwrap();
            }
            if *aged {
                set_old(&home);
                if record.is_some() {
                    set_old(&home.join("record.json"));
                }
            }
            home
        })
        .collect();
    collect_owned(&paths, &Vec::new().into(), &mut Sweep::new(false)).unwrap();
    let gone: Vec<bool> = homes.iter().map(|home| !home.exists()).collect();
    let expected: Vec<bool> = cases.iter().map(|case| case.3).collect();
    assert_eq!(gone, expected);
}

#[test]
fn workflow_runs_sweep_removes_aged_stray_file_and_symlink_and_continues() {
    use crate::store::workflow_run::{Ended, Ending, Record};

    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let runs_dir = paths.workflow_runs_dir();
    fs::create_dir_all(&runs_dir).unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let set_old = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();

    let stray_file = runs_dir.join(".DS_Store");
    fs::write(&stray_file, b"stray").unwrap();
    set_old(&stray_file);

    let external_target = temp.path().join("external-target");
    fs::create_dir_all(&external_target).unwrap();
    let external_file = external_target.join("keep.txt");
    fs::write(&external_file, b"keep").unwrap();
    let stray_link = runs_dir.join("stray-link");
    std::os::unix::fs::symlink(&external_target, &stray_link).unwrap();
    let old_unix = nix::sys::time::TimeSpec::from_duration(
        old.duration_since(SystemTime::UNIX_EPOCH).unwrap(),
    );
    nix::sys::stat::utimensat(
        nix::fcntl::AT_FDCWD,
        &stray_link,
        &old_unix,
        &old_unix,
        nix::sys::stat::UtimensatFlags::NoFollowSymlink,
    )
    .unwrap();

    let id = crate::ids::WorkflowRunId::new();
    let finished_home = runs_dir.join(id.as_str());
    fs::create_dir_all(&finished_home).unwrap();
    let mut record = Record::sample(id, Path::new("/checkout"));
    record.ended = Some(Ended {
        ending: Ending::Canceled,
        at: jiff::Timestamp::UNIX_EPOCH,
        open: Vec::new(),
    });
    record.report = false;
    record.owed = Vec::new();
    let record_path = finished_home.join("record.json");
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    set_old(&record_path);
    set_old(&finished_home);

    collect_owned(&paths, &Vec::new().into(), &mut Sweep::new(false)).unwrap();
    assert!(!stray_file.exists());
    assert!(fs::symlink_metadata(&stray_link).is_err());
    assert!(external_file.exists());
    assert!(!finished_home.exists());
}

#[test]
fn workflow_runs_tree_removal_releases_workspace_lock() {
    use crate::store::workflow_run::{Ended, Ending, Record};

    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let set_old = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();

    let id = crate::ids::WorkflowRunId::new();
    let script_home = paths.workflow_runs_dir().join(id.as_str());
    fs::create_dir_all(&script_home).unwrap();
    let mut record = Record::sample(id, Path::new("/checkout"));
    record.ended = Some(Ended {
        ending: Ending::Canceled,
        at: jiff::Timestamp::UNIX_EPOCH,
        open: Vec::new(),
    });
    record.report = false;
    record.owed = Vec::new();
    let record_path = script_home.join("record.json");
    fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
    set_old(&record_path);
    set_old(&script_home);

    let legacy_id = crate::ids::WorkflowRunId::new();
    let legacy_home = paths.workflow(&legacy_id);
    fs::create_dir_all(&legacy_home.home).unwrap();
    fs::write(&legacy_home.record, b"{}").unwrap();
    set_old(&legacy_home.record);
    set_old(&legacy_home.home);

    let mut removals = 0usize;
    let mut sweep = Sweep::new(false);
    collect_owned_with(&paths, &Vec::new().into(), &mut sweep, |sweep, path| {
        removals += 1;
        let acquired = crate::disk::lock::WorkspaceLock::try_acquire(&paths.workspace_lock)
            .unwrap()
            .is_some();
        assert!(
            acquired,
            "workspace lock must be released before removing {}",
            path.display()
        );
        sweep.remove_tree(path)
    })
    .unwrap();
    assert_eq!(removals, 2);
    assert!(!script_home.exists());
    assert!(!legacy_home.home.exists());
}

#[test]
fn workflow_runs_removal_error_continues_deleting_remaining_detached_trees() {
    use crate::store::workflow_run::{Ended, Ending, Record};

    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let set_old = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();

    for _ in 0..2 {
        let id = crate::ids::WorkflowRunId::new();
        let home = paths.workflow_runs_dir().join(id.as_str());
        fs::create_dir_all(&home).unwrap();
        let mut record = Record::sample(id, Path::new("/checkout"));
        record.ended = Some(Ended {
            ending: Ending::Canceled,
            at: jiff::Timestamp::UNIX_EPOCH,
            open: Vec::new(),
        });
        record.report = false;
        record.owed = Vec::new();
        let record_path = home.join("record.json");
        fs::write(&record_path, serde_json::to_vec(&record).unwrap()).unwrap();
        set_old(&record_path);
        set_old(&home);
    }

    let mut attempts = 0usize;
    let err = collect_owned_with(
        &paths,
        &Vec::new().into(),
        &mut Sweep::new(false),
        |sweep, path| {
            attempts += 1;
            if attempts == 1 {
                return Err(GcErr::io(path)(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "blocked first tree",
                )));
            }
            sweep.remove_tree(path)
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("blocked first tree"), "{err}");
    assert_eq!(
        attempts, 2,
        "a removal error on one detached workflow run must not abort remaining detached runs"
    );
    let remaining: Vec<_> = fs::read_dir(paths.workflow_runs_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining.len(), 1, "remaining entries: {remaining:?}");
    assert!(
        remaining[0].starts_with(".gc-removing."),
        "only the failed detached tree should remain: {remaining:?}"
    );
}

#[test]
fn older_workflow_homes_expire_by_age_whatever_wrote_them() {
    const TABLE_VERSION: u32 = 19;
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    let set_old = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();
    let mut cases: Vec<(Option<Vec<u8>>, bool, bool)> = Vec::new();
    for (state, report) in [
        ("done", "sent"),
        ("failed", "none"),
        ("canceled", "none"),
        ("active", "none"),
        ("parked", "none"),
        ("failed", "owed"),
    ] {
        let record = serde_json::json!({
            "version":TABLE_VERSION, "id":crate::ids::WorkflowRunId::new(), "workflow":"review",
            "spec_dir":"/definitions/review", "prompt":null,
            "scope":{"kind":"worktree","path":"/project"}, "project_root":"/project",
            "created_at":"2026-01-01T00:00:00Z", "state":state, "park":null, "node":"pr",
            "entered_at":"2026-01-01T00:00:00Z", "input":null, "key":null, "recheck_at":null,
            "wait":null, "visits":{}, "deadline":null,
            "deadline_fired":false, "next_seq":1, "attempt":null, "prev_attempt":null,
            "terminal_at":null, "task":"nightly", "report":report
        });
        let bytes = serde_json::to_vec(&record).unwrap();
        cases.push((Some(bytes.clone()), true, false));
        cases.push((Some(bytes), true, true));
    }
    let older = format!(r#"{{"version":{},"state":"active"}}"#, TABLE_VERSION - 1);
    for bytes in [
        &b"corrupt"[..],
        older.as_bytes(),
        br#"{"version":999,"state":"active"}"#,
    ] {
        cases.push((Some(bytes.to_vec()), true, false));
        cases.push((Some(bytes.to_vec()), true, true));
        cases.push((Some(bytes.to_vec()), false, true));
    }
    cases.push((None, true, false));
    cases.push((None, false, false));
    cases.push((None, true, true));
    let homes: Vec<_> = cases
        .iter()
        .map(|(record, aged, finished)| {
            let id = crate::ids::WorkflowRunId::new();
            let home = if *finished {
                paths.finished_workflow(&id)
            } else {
                paths.workflow(&id)
            };
            fs::create_dir_all(home.home.join("work")).unwrap();
            fs::write(home.home.join("workflow.toml"), "spec").unwrap();
            if let Some(record) = record {
                fs::write(&home.record, record).unwrap();
            }
            if *aged {
                set_old(if record.is_some() {
                    &home.record
                } else {
                    &home.home
                });
            }
            home
        })
        .collect();
    let mut preview = Sweep::new(true);
    let collected = collect_owned(&paths, &Vec::new().into(), &mut preview);
    assert!(
        collected.is_ok(),
        "unreadable workflow homes must not block GC: {collected:?}"
    );
    assert!(homes.iter().all(|home| home.home.exists()));
    let mut actual = Sweep::new(false);
    collect_owned(&paths, &Vec::new().into(), &mut actual).unwrap();
    assert_eq!(actual.tally(), preview.tally());
    let gone: Vec<_> = cases
        .iter()
        .zip(&homes)
        .map(|((record, aged, finished), home)| {
            (record.is_some(), *aged, *finished, !home.home.exists())
        })
        .collect();
    assert_eq!(
        gone,
        cases
            .iter()
            .map(|(record, aged, finished)| { (record.is_some(), *aged, *finished, *aged) })
            .collect::<Vec<_>>(),
        "aged homes in the older live and finished directories go whatever their record holds"
    );
}

#[test]
fn owned_sweep_keeps_a_relaunch_with_a_fresh_direct_child() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let unit = paths.agents_dir.join("resumed");
    fs::create_dir_all(unit.join("scratch")).unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    fs::File::open(&unit).unwrap().set_modified(old).unwrap();
    let mut agent = crate::testkit::agent_state("claude", "ended", jiff::Timestamp::now());
    agent.name = Some("resumed".to_owned());
    agent.ended_at = Some(jiff::Timestamp::try_from(old).unwrap());
    collect_owned(&paths, &vec![agent].into(), &mut Sweep::new(false)).unwrap();
    assert!(unit.join("scratch").exists());
}

#[test]
fn audit_expires_then_trims_oldest_with_dry_run_parity() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    fs::create_dir_all(paths.audit_path("")).unwrap();
    let now = SystemTime::now();
    let expired = paths.audit_path("expired.jsonl");
    let oldest = paths.audit_path("a-oldest.jsonl");
    let newest = paths.audit_path("newest.jsonl");
    for (path, days, bytes) in [
        (&expired, 31, 1),
        (&oldest, 29, crate::disk::retention::AUDIT_MAX_BYTES),
        (&newest, 29, 1),
    ] {
        let file = fs::File::create(path).unwrap();
        file.set_len(bytes).unwrap();
        file.set_modified(now - Duration::from_secs(days * 86_400))
            .unwrap();
    }
    let mut preview = Sweep::new(true);
    collect_audit(&paths, &mut preview).unwrap();
    assert_eq!(preview.tally().files_removed, 2);
    assert!(expired.exists() && oldest.exists() && newest.exists());
    let mut actual = Sweep::new(false);
    collect_audit(&paths, &mut actual).unwrap();
    assert_eq!(preview.tally(), actual.tally());
    assert!(!expired.exists() && !oldest.exists() && newest.exists());
}

#[test]
fn default_sweep_preserves_transcript_and_messages_outside_the_audit_cap() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let expired = paths.audit_path("expired.jsonl");
    let oldest = paths.audit_path("a-oldest.jsonl");
    let newest = paths.audit_path("newest.jsonl");
    let transcript = paths.transcript_dir.join("old.jsonl");
    let messages = paths.message_history_dir.join("old.jsonl");
    let history_size = 40 * 1024 * 1024;
    for dir in [&paths.transcript_dir, &paths.message_history_dir] {
        fs::create_dir_all(dir.join("empty")).unwrap();
    }
    let now = SystemTime::now();
    for (path, days, bytes) in [
        (&expired, 31, 1),
        (&oldest, 29, retention::AUDIT_MAX_BYTES),
        (&newest, 29, 1),
        (&transcript, 60, history_size),
        (&messages, 60, history_size),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = fs::File::create(path).unwrap();
        file.set_len(bytes).unwrap();
        file.set_modified(now - Duration::from_secs(days * 86_400))
            .unwrap();
    }
    let sweep = |dry_run| {
        collect_state(
            &paths,
            GcPolicy {
                older_than: retention::DEFAULT_OLDER_THAN,
                tmp_grace: retention::DEFAULT_TMP_GRACE,
                transcript_retention: HistoryRetention::Forever,
                team_notes_retention: HistoryRetention::Forever,
                team_notes_open: |_| false,
            },
            dry_run,
            &|_| Ok(false),
            &|_| temp_owner,
        )
        .unwrap()
        .0
    };
    let preview = sweep(true);
    assert!(transcript.exists() && messages.exists() && expired.exists() && oldest.exists());
    let actual = sweep(false);
    assert!(
        transcript.exists() && messages.exists(),
        "history has its own retention"
    );
    assert!(
        paths.transcript_dir.join("empty").exists()
            && paths.message_history_dir.join("empty").exists()
    );
    assert!(!expired.exists() && !oldest.exists() && newest.exists());
    for (class, removed, retained) in [("audit", 2, 1), ("transcript", 0, 2 * history_size)] {
        let row = actual
            .iter()
            .find(|row| row.class == class)
            .expect("class row");
        assert_eq!(preview.iter().find(|row| row.class == class), Some(row));
        assert_eq!(row.files_removed, removed);
        if class == "transcript" {
            assert_eq!(row.bytes_removed, 0);
        }
        assert_eq!(
            serde_json::to_value(row).unwrap()["bytes_retained"],
            retained
        );
    }
}

#[test]
fn owned_sweep_reads_the_holder_not_a_late_end_of_a_replaced_session() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let unit = paths.agents_dir.join("coder");
    fs::create_dir_all(unit.join("scratch")).unwrap();
    let old = SystemTime::now() - Duration::from_secs(8 * 86_400);
    fs::File::open(unit.join("scratch"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    fs::File::open(&unit).unwrap().set_modified(old).unwrap();
    let now = jiff::Timestamp::now();
    let mut holder =
        crate::testkit::agent_state("claude", "s2", now - jiff::SignedDuration::from_hours(1));
    holder.name = Some("coder".to_owned());
    holder.launch_id = Some("launch_a".into());
    holder.epoch = 1;
    let mut replaced = crate::testkit::agent_state("claude", "s1", now);
    replaced.name = Some("coder".to_owned());
    replaced.launch_id = Some("launch_a".into());
    replaced.ended_at = Some(jiff::Timestamp::try_from(old).unwrap());
    collect_owned(
        &paths,
        &vec![holder, replaced].into(),
        &mut Sweep::new(false),
    )
    .unwrap();
    assert!(
        unit.join("scratch").exists(),
        "the live agent keeps its unit"
    );
}

#[test]
fn collect_state_reports_per_class_counts_and_wait_outputs_for_preview_and_apply() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    let old = SystemTime::now() - Duration::from_secs(15 * 86_400);
    let age = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();

    fs::create_dir_all(&paths.events_archive_dir).unwrap();
    let log_file = paths
        .events_archive_dir
        .join("events.00000000000000000000000000000001.jsonl");
    fs::write(&log_file, b"log-entry").unwrap();
    age(&log_file);

    let notes_run = paths.team_notes_dir.join("old-run");
    fs::create_dir_all(&notes_run).unwrap();
    let notes_manifest = notes_run.join("run.json");
    let manifest_json = serde_json::json!({
        "version": 1,
        "team": "forge",
        "created_at": "2026-11-07T00:00:00Z",
        "checkout": temp.path(),
    });
    fs::write(&notes_manifest, serde_json::to_vec(&manifest_json).unwrap()).unwrap();
    age(&notes_manifest);
    age(&notes_run);
    let notes_bytes = crate::disk::usage::dir_size(&notes_run);

    let owned_unit = paths.agents_dir.join("orphan");
    fs::create_dir_all(&owned_unit).unwrap();
    let owned_note = owned_unit.join("note");
    fs::write(&owned_note, b"owned-note").unwrap();
    age(&owned_note);
    age(&owned_unit);
    let owned_bytes = crate::disk::usage::dir_size(&owned_unit);

    let tmp_unit = paths.temp_unit_dir(Some("orphan"));
    fs::create_dir_all(&tmp_unit).unwrap();
    let tmp_note = tmp_unit.join("note");
    fs::write(&tmp_note, b"tmp-note").unwrap();
    age(&tmp_note);
    age(&tmp_unit);
    let tmp_bytes = crate::disk::usage::dir_size(&tmp_unit);

    let out_reader = paths.out_reader_dir(Some("armer"));
    fs::create_dir_all(&out_reader).unwrap();
    let wait_out = out_reader.join("wait-old.output");
    fs::write(&wait_out, b"wait-out").unwrap();
    age(&wait_out);
    let out_bytes = b"wait-out".len() as u64 + fs::symlink_metadata(&out_reader).unwrap().len();

    let stale_lock = paths.lock_path("stale.lock");
    fs::create_dir_all(stale_lock.parent().unwrap()).unwrap();
    fs::write(&stale_lock, b"lockdata").unwrap();
    let held_lock_path = paths.lock_path("held.lock");
    let _held_lock = crate::disk::lock::WorkspaceLock::acquire(&held_lock_path).unwrap();

    let empty_dir = paths.empty_room_dir().join("gone");
    fs::create_dir_all(&empty_dir).unwrap();
    let empty_file = empty_dir.join("report");
    fs::write(&empty_file, b"empty-note").unwrap();
    age(&empty_file);
    age(&empty_dir);
    let empty_bytes = crate::disk::usage::dir_size(&empty_dir);

    let transcript_file = paths.transcript_dir.join("old.jsonl");
    fs::create_dir_all(&paths.transcript_dir).unwrap();
    fs::write(&transcript_file, b"transcript-row").unwrap();
    age(&transcript_file);

    let run = |dry_run| {
        collect_state(
            &paths,
            GcPolicy {
                older_than: retention::DEFAULT_OLDER_THAN,
                tmp_grace: retention::DEFAULT_TMP_GRACE,
                transcript_retention: HistoryRetention::Duration(Duration::from_secs(86_400)),
                team_notes_retention: HistoryRetention::Duration(Duration::from_secs(86_400)),
                team_notes_open: |_| false,
            },
            dry_run,
            &|_| Ok(false),
            &|_| temp_owner,
        )
        .unwrap()
    };

    let (preview, preview_waits) = run(true);
    for path in [
        &log_file,
        &notes_run,
        &owned_unit,
        &tmp_unit,
        &wait_out,
        &stale_lock,
        &held_lock_path,
        &empty_dir,
        &transcript_file,
    ] {
        assert!(path.exists(), "dry-run must preserve {}", path.display());
    }

    let (applied, applied_waits) = run(false);
    assert_eq!((preview_waits, applied_waits), (1, 1));

    let row = |rows: &[crate::store::gc::ClassReport], name: &str| {
        let found = rows
            .iter()
            .find(|row| row.class == name)
            .unwrap_or_else(|| panic!("missing class row `{name}`"));
        (
            found.files_removed,
            found.bytes_removed,
            found.locks_would_check,
            found.bytes_retained,
        )
    };
    let expected_shared = [
        ("log", (1, b"log-entry".len() as u64, 0, None)),
        ("team-notes", (1, notes_bytes, 0, Some(0))),
        ("owned", (1, owned_bytes, 0, None)),
        ("tmp", (1, tmp_bytes, 0, None)),
        ("out", (1, out_bytes, 0, None)),
        ("empty", (1, empty_bytes, 0, None)),
        (
            "transcript",
            (1, b"transcript-row".len() as u64, 0, Some(0)),
        ),
    ];
    for (class, expected) in expected_shared {
        assert_eq!(row(&preview, class), expected, "preview `{class}`");
        assert_eq!(row(&applied, class), expected, "applied `{class}`");
    }
    assert_eq!(row(&preview, "locks"), (0, 0, 2, None));
    assert_eq!(
        row(&applied, "locks"),
        (2, b"lockdata".len() as u64, 0, None)
    );

    for path in [
        &log_file,
        &notes_run,
        &owned_unit,
        &tmp_unit,
        &wait_out,
        &stale_lock,
        &empty_dir,
        &transcript_file,
    ] {
        assert!(!path.exists(), "apply must remove {}", path.display());
    }
    assert!(held_lock_path.exists());
}

#[test]
fn log_class_sweep_removes_only_aged_uuid_archive_files() {
    let temp = tempfile::tempdir().unwrap();
    let paths = crate::StatePaths::under(
        crate::WorkspaceId::from_project_root(temp.path()),
        temp.path(),
    )
    .unwrap();
    paths.ensure_dirs().unwrap();
    fs::create_dir_all(&paths.events_archive_dir).unwrap();
    let old = SystemTime::now() - Duration::from_secs(15 * 86_400);
    let age = |path: &Path| fs::File::open(path).unwrap().set_modified(old).unwrap();

    let stale_archive = paths
        .events_archive_dir
        .join("events.00000000000000000000000000000001.jsonl");
    let fresh_archive = paths
        .events_archive_dir
        .join("events.00000000000000000000000000000002.jsonl");
    let stray = paths.events_archive_dir.join("events.old.jsonl");
    let short_hex = paths.events_archive_dir.join("events.000000.jsonl");
    let dir_entry = paths
        .events_archive_dir
        .join("events.00000000000000000000000000000003.jsonl");
    let nested_file = dir_entry.join("nested.jsonl");
    for file in [&stale_archive, &fresh_archive, &stray, &short_hex] {
        fs::write(file, b"archive-bytes").unwrap();
    }
    fs::create_dir(&dir_entry).unwrap();
    fs::write(&nested_file, b"nested").unwrap();
    for path in [&stale_archive, &stray, &short_hex, &nested_file, &dir_entry] {
        age(path);
    }

    #[cfg(unix)]
    let (link_target, link_entry) = {
        let target = temp.path().join("outside-target.jsonl");
        fs::write(&target, b"keep-target").unwrap();
        age(&target);
        let link = paths
            .events_archive_dir
            .join("events.00000000000000000000000000000004.jsonl");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let old_unix = nix::sys::time::TimeSpec::from_duration(
            old.duration_since(SystemTime::UNIX_EPOCH).unwrap(),
        );
        nix::sys::stat::utimensat(
            nix::fcntl::AT_FDCWD,
            &link,
            &old_unix,
            &old_unix,
            nix::sys::stat::UtimensatFlags::NoFollowSymlink,
        )
        .unwrap();
        (target, link)
    };

    let run = |dry_run| {
        collect_state(
            &paths,
            GcPolicy {
                older_than: retention::DEFAULT_OLDER_THAN,
                tmp_grace: retention::DEFAULT_TMP_GRACE,
                transcript_retention: HistoryRetention::Forever,
                team_notes_retention: HistoryRetention::Forever,
                team_notes_open: |_| false,
            },
            dry_run,
            &|_| Ok(false),
            &|_| temp_owner,
        )
        .unwrap()
        .0
        .into_iter()
        .find(|row| row.class == "log")
        .expect("log class row")
    };

    let preview = run(true);
    assert_eq!(preview.files_removed, 1);
    assert_eq!(preview.bytes_removed, b"archive-bytes".len() as u64);
    assert!(stale_archive.exists());

    let applied = run(false);
    assert_eq!(applied.files_removed, 1);
    assert_eq!(applied.bytes_removed, b"archive-bytes".len() as u64);
    assert!(!stale_archive.exists());
    assert!(fresh_archive.exists());
    assert!(stray.exists());
    assert!(short_hex.exists());
    assert!(nested_file.exists());
    #[cfg(unix)]
    {
        assert!(fs::symlink_metadata(&link_entry).is_ok());
        assert!(link_target.exists());
    }
}
