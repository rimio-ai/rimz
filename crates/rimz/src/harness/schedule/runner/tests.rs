use std::fs::File;
use std::path::Path;

use anyhow::bail;

use super::deliver::FireScope;
use super::*;
use crate::harness::schedule::TaskKind;
use crate::harness::schedule::run_control::{
    RunLockState, held_run_lock, in_flight_run, probe_run_lock_path,
};
use crate::harness::schedule::test_homes::dead_mark;

/// Every test process under `cargo xtask test` shares one RIMZ_HOME, so a machine task's arming
/// and strike key would be shared with every sibling built here; an instance key is scoped to
/// the test's own root.
fn backlog_fire<'a>(root: &Path, catalog: &'a TaskCatalog) -> TaskFire<'a> {
    TaskFire::new(
        "pending",
        LoadedTask::new(
            "pending",
            TaskEntry {
                root: root.to_owned(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                cron: Some("0 * * * *".into()),
                overlap: Some(crate::config::OverlapPolicy::Coalesce),
                ..Default::default()
            },
            catalog::TaskSource::Instance,
        ),
        catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap()
}

fn seed_backlog(root: &Path, task: &TaskId) {
    let paths = StatePaths::for_project_root(root).unwrap();
    crate::disk::atomic::write_temp_then_rename(
        &super::super::backlog::path(&paths),
        &serde_json::json!({"version":1, "tasks":{task.as_str():{"triggers":[{"arrived_at":Timestamp::now(),"signal":null,"absorbed":0}]}}})
    ).unwrap();
}

#[test]
fn terminal_records_name_the_lock_that_refused_other_fires() {
    for unreadable_backlog in [false, true] {
        let root = tempfile::tempdir().unwrap();
        record_room(root.path()).unwrap();
        let paths = StatePaths::for_project_root(root.path()).unwrap();
        let catalog = TaskCatalog::load(Some(root.path())).unwrap();
        let mut fire = backlog_fire(root.path(), &catalog);
        assert!(fire.core.prepare_run_lock().unwrap().is_none());
        let (_, Some(info)) = held_run_lock("pending", root.path()).unwrap().unwrap() else {
            panic!("holder is recorded")
        };
        let mut refused = backlog_fire(root.path(), &catalog);
        let refused = refused.core.prepare_run_lock().unwrap().unwrap();
        assert_eq!(refused.record.result, LoopRunResult::Deferred);
        assert_eq!(refused.record.holder, Some(info));
        assert_eq!(refused.record.run_lock, None);
        std::fs::write(
            backlog::path(&paths),
            if unreadable_backlog {
                "not json"
            } else {
                r#"{"version":1,"tasks":{}}"#
            },
        )
        .unwrap();

        let done = fire.core.record_terminal_with(
            LoopRunResult::Completed,
            LoopRunPresentation::default(),
            TaskFireNotice::None,
            None,
            |_| {},
        );
        assert_eq!(done.record.run_lock, Some(info));
        let recorded = run_log::task_records(
            &crate::disk::paths::logs_dir(),
            &fire.core.task_id,
            Some(root.path()),
        );
        assert_eq!(recorded.last().unwrap().run_lock, Some(info));
    }
}

#[test]
fn nonretaining_agent_decisions_tolerate_an_unreadable_backlog() {
    for contents in ["not json", r#"{"version":2,"tasks":{}}"#] {
        for mode in [LoopRunMode::Scheduled, LoopRunMode::Manual] {
            for overlap in [
                None,
                Some(OverlapPolicy::Skip),
                Some(OverlapPolicy::Coalesce),
                Some(OverlapPolicy::Queue),
                Some(OverlapPolicy::Replace),
                Some(OverlapPolicy::Allow),
            ] {
                let root = tempfile::tempdir().unwrap();
                record_room(root.path()).unwrap();
                let paths = StatePaths::for_project_root(root.path()).unwrap();
                let catalog = TaskCatalog::load(Some(root.path())).unwrap();
                let name = "unreadable-backlog-agent";
                // `allow` is refused on a shell row, so its case fires an agent row.
                let agent = overlap == Some(OverlapPolicy::Allow);
                let mut fire = TaskFire::new(
                    name,
                    LoadedTask::new(
                        name,
                        TaskEntry {
                            root: root.path().to_owned(),
                            kind: agent.then_some(LaunchKind::Agent),
                            target: agent.then(|| "claude".to_owned()),
                            args: vec!["true".to_owned()],
                            timeout: (!agent).then(|| "1m".to_owned()),
                            cron: Some("0 * * * *".into()),
                            overlap,
                            ..Default::default()
                        },
                        catalog::TaskSource::Config,
                    ),
                    &catalog,
                    mode,
                    Timestamp::now(),
                    Arc::new(MachineConfig::default()),
                    None,
                    Instant::now(),
                )
                .unwrap();
                fire.core.prepare_run_lock().unwrap();
                let path = backlog::path(&paths);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, contents).unwrap();
                let result = fire.core.reconcile_backlog();
                if mode == LoopRunMode::Scheduled && overlap.unwrap_or_default().retains_triggers()
                {
                    assert!(
                        result.is_err(),
                        "a retaining scheduled fire must stay strict"
                    );
                    continue;
                }
                assert!(
                    matches!(result, Ok(None)),
                    "an unrelated unreadable backlog must not cause an errored strike: {mode:?}, {overlap:?}"
                );
                let done = fire.core.record_terminal_with(
                    LoopRunResult::Completed,
                    LoopRunPresentation::default(),
                    TaskFireNotice::None,
                    None,
                    |_| {},
                );
                assert_eq!(done.record.result, LoopRunResult::Completed);
                assert_eq!(done.transition, RunTransition::Recorded);
                assert!(
                    !super::super::strikes::load()
                        .unwrap()
                        .contains_key(&fire.core.task.key(name))
                );
            }
        }
    }
}

#[test]
fn reconciliation_keeps_firing_order_on_acquisition_and_after_admission() {
    for after_admission in [false, true] {
        let root = tempfile::tempdir().unwrap();
        record_room(root.path()).unwrap();
        let paths = StatePaths::for_project_root(root.path()).unwrap();
        let catalog = TaskCatalog::load(Some(root.path())).unwrap();
        let mut fire = backlog_fire(root.path(), &catalog);
        let (own_time, own_from, own_to, waiting_time, waiting_from, waiting_to) =
            if after_admission {
                (2, "b", "c", 1, "a", "b")
            } else {
                (1, "a", "b", 2, "b", "c")
            };
        fire.core.now = Timestamp::from_second(own_time).unwrap();
        fire.core.signal = Some(
            serde_json::from_value(serde_json::json!({
                "name": "trunk.moved", "source": "git",
                "payload": {"from": own_from, "to": own_to}
            }))
            .unwrap(),
        );
        if after_admission {
            fire.core.prepare_run_lock().unwrap();
        }
        let mut locked = LockedBacklog::acquire(&paths).unwrap();
        locked.record.tasks.insert(fire.core.task_id.to_string(), serde_json::from_value(serde_json::json!({
            "triggers": [{"arrived_at": Timestamp::from_second(waiting_time).unwrap(),
                "signal": {"name": "trunk.moved", "payload": {"from": waiting_from, "to": waiting_to}},
                "absorbed": 0}]
        })).unwrap());
        locked.save().unwrap();
        drop(locked);
        if after_admission {
            assert!(fire.core.reconcile_backlog().unwrap().is_none());
        } else {
            assert!(fire.core.prepare_run_lock().unwrap().is_none());
        }
        assert_eq!(
            fire.core.signal.as_ref().unwrap().payload,
            *serde_json::json!({"from": "a", "to": "c"})
                .as_object()
                .unwrap()
        );
        assert_eq!(fire.core.waiting_trigger().arrived_at.as_second(), 2);
        assert_eq!(fire.core.absorbed, 1);
    }
}

#[test]
fn stop_marks_retype_the_holder_once_and_replacements_never_strike() {
    for cause in [backlog::StopCause::Stop, backlog::StopCause::Replace] {
        let root = tempfile::tempdir().unwrap();
        record_room(root.path()).unwrap();
        let paths = StatePaths::for_project_root(root.path()).unwrap();
        let catalog = TaskCatalog::load(Some(root.path())).unwrap();
        for strike in 1..=3 {
            let mut fire = backlog_fire(root.path(), &catalog);
            fire.core.prepare_run_lock().unwrap();
            let (_, Some(info)) = held_run_lock("pending", root.path()).unwrap().unwrap() else {
                panic!("holder is recorded")
            };
            let mut locked = LockedBacklog::acquire(&paths).unwrap();
            locked
                .record
                .tasks
                .entry(fire.core.task_id.to_string())
                .or_default()
                .stopping = Some(backlog::StopMark {
                pid: info.pid,
                started_at: info.started_at,
                cause,
            });
            locked.save().unwrap();
            drop(locked);
            let done = fire.core.record_terminal_with(
                LoopRunResult::Canceled,
                LoopRunPresentation::default(),
                TaskFireNotice::None,
                None,
                |_| {},
            );
            assert_eq!(done.record.result, LoopRunResult::Canceled);
            assert_eq!(
                done.record.error.as_deref(),
                Some(if cause == backlog::StopCause::Replace {
                    "replaced by a newer trigger"
                } else {
                    "stopped by rimz loop stop"
                })
            );
            assert!(
                !backlog::load(&paths)
                    .unwrap()
                    .tasks
                    .contains_key(fire.core.task_id.as_str()),
                "the recording runner must clear its mark"
            );
            assert!(
                !matches!(done.transition, RunTransition::AutoDisabled { .. }),
                "stop {strike} by {cause:?} must not strike"
            );
        }
    }
}

#[test]
fn arrival_reprobes_a_released_lock_and_absorbs_the_waiting_slot() {
    let root = tempfile::tempdir().unwrap();
    record_room(root.path()).unwrap();
    let catalog = TaskCatalog::load(Some(root.path())).unwrap();
    let mut fire = backlog_fire(root.path(), &catalog);
    seed_backlog(root.path(), &fire.core.task_id);
    assert!(fire.core.prepare_run_lock().unwrap().is_none());
    assert!(
        fire.core.run_lock.is_some(),
        "an arrival that finds the lock free runs"
    );
    assert_eq!(
        serde_json::to_value(fire.core.terminal_record(LoopRunResult::Completed)).unwrap()["absorbed"],
        1
    );
}

#[test]
fn release_unlocks_under_the_backlog_lock_and_spawns_only_when_triggers_wait() {
    for pending in [false, true] {
        let root = tempfile::tempdir().unwrap();
        record_room(root.path()).unwrap();
        let paths = StatePaths::for_project_root(root.path()).unwrap();
        let catalog = TaskCatalog::load(Some(root.path())).unwrap();
        let mut fire = backlog_fire(root.path(), &catalog);
        fire.core.mode = LoopRunMode::Manual;
        fire.core.prepare_run_lock().unwrap();
        if pending {
            seed_backlog(root.path(), &fire.core.task_id);
        }
        let lock_file = run_lock_file_name(fire.core.task_id.as_str(), None);
        let mut spawns = 0;
        fire.core
            .release_run_lock_with(|_, _, _| {
                spawns += 1;
                assert!(
                    crate::disk::lock::WorkspaceLock::try_acquire(
                        &paths.lock_path("loop-backlog.lock")
                    )
                    .unwrap()
                    .is_none()
                );
                assert!(matches!(
                    probe_run_lock_path(
                        &run_lock_path(&lock_file, &fire_entry(root.path())).unwrap()
                    )
                    .unwrap(),
                    RunLockState::Held(_)
                ));
                Ok(())
            })
            .unwrap();
        assert_eq!(spawns, usize::from(pending));
        assert!(
            fire.core.run_lock.is_none(),
            "release must let go even when nothing waits"
        );
    }
}

fn fire_entry(root: &Path) -> TaskEntry {
    TaskEntry {
        root: root.to_owned(),
        ..Default::default()
    }
}

#[test]
fn a_cold_check_observes_the_run_lock_before_it_can_execute() {
    let root = tempfile::tempdir().unwrap();
    let catalog = TaskCatalog::load(Some(root.path())).unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    let mut fire = backlog_fire(root.path(), &catalog);
    fire.core.entry.overlap = None;
    let task = fire.core.task_id.clone();
    let mut checked = false;
    fire.prepare(
        &mut |_| {
            checked = true;
            let path = runtime.lock_path(run_lock_file_name(task.as_str(), None));
            assert!(
                matches!(probe_run_lock_path(&path).unwrap(), RunLockState::Held(_)),
                "a cold check must already own the run lock"
            );
            Ok(())
        },
        &mut crate::launcher::workflow_start::start_task_command,
        &mut |_, _, _| {},
    )
    .unwrap();
    assert!(checked);
}

#[test]
fn a_drainer_claims_nothing_while_held_then_pops_exactly_one_when_free() {
    let root = tempfile::tempdir().unwrap();
    record_room(root.path()).unwrap();
    let catalog = TaskCatalog::load(Some(root.path())).unwrap();
    let mut fire = backlog_fire(root.path(), &catalog);
    seed_backlog(root.path(), &fire.core.task_id);
    let lock_path = run_lock_path(
        &run_lock_file_name(fire.core.task_id.as_str(), None),
        &fire_entry(root.path()),
    )
    .unwrap();
    let RunLockAttempt::Acquired(held) =
        acquire_run_lock_file(&lock_path, Some(TaskKind::Routine)).unwrap()
    else {
        panic!("fixture takes lock")
    };
    assert!(!fire.take_backlog().unwrap());
    assert!(!fire.core.finished, "held drainer writes no row");
    drop(held);
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let arrived_at =
        backlog::load(&paths).unwrap().tasks[fire.core.task_id.as_str()].triggers[0].arrived_at;
    assert!(
        fire.take_backlog().unwrap(),
        "free drainer must claim waiting work"
    );
    assert_eq!(fire.core.waiting_trigger().arrived_at, arrived_at);
    assert!(!fire.core.finished);
}

fn record_room(root: &Path) -> Result<()> {
    let workspace = crate::workspace::WorkspaceResolver::resolve(root, None)?;
    let paths = StatePaths::for_project_root(root)?;
    let runtime = RuntimePaths::for_state(&paths)?;
    crate::Store::open(paths, runtime)?.record_workspace(&workspace)?;
    Ok(())
}

#[test]
fn scheduled_workflow_rechecks_launch_memory_under_early_and_late_run_locks() {
    // A machine task's record is shared by every test process.
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::runner::tests::scheduled_workflow_rechecks_launch_memory_under_early_and_late_run_locks",
    ) {
        return;
    }
    let mut outcomes = Vec::new();
    for late in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let seed = || {
            let binding =
                task_record::Binding::for_task("land", catalog::TaskSource::Config, root.path());
            task_record_store::mutate(|records| {
                let (task, record) = records.bind(&binding);
                record.marks.insert(
                    root.path().to_owned(),
                    FireMark::open(
                        &task,
                        crate::harness::schedule::task_record::ScopeKind::Worktree,
                    ),
                );
            })
            .unwrap();
        };
        if !late {
            record_room(root.path()).unwrap();
            seed();
        }
        let catalog = TaskCatalog::load(Some(root.path())).unwrap();
        let mut fire = TaskFire::new(
            "land",
            LoadedTask::new(
                "land",
                TaskEntry {
                    root: root.path().to_owned(),
                    args: vec!["true".to_owned()],
                    timeout: Some("1m".to_owned()),
                    once_per_checkout: Some(true),
                    when: Some(vec!["pr=open".into()]),
                    ..Default::default()
                },
                catalog::TaskSource::Config,
            ),
            &catalog,
            LoopRunMode::Scheduled,
            Timestamp::now(),
            Arc::new(MachineConfig::default()),
            None,
            Instant::now(),
        )
        .unwrap();
        let mut calls = 0;
        let result = fire.prepare(
            &mut |_| {
                calls += 1;
                if !late {
                    bail!("room birth must not be reached");
                }
                record_room(root.path())?;
                seed();
                Ok(())
            },
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        );
        outcomes.push((
            matches!(result, Ok(TaskFirePlan::AlreadyLaunched)),
            calls,
            fire.core.run_lock.is_some(),
        ));
    }
    // Launch memory is read before the lease, then again under it after the room is born.
    assert_eq!(outcomes, vec![(true, 0, false), (true, 1, true)]);
}

#[test]
fn at_lock_refusals_store_the_holder_without_freezing_its_age() {
    let holder = RunLockInfo {
        pid: 42424,
        started_at: Timestamp::now() - jiff::SignedDuration::from_secs(25 * 60),
    };
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for (mode, policy) in [
        (LoopRunMode::Scheduled, OverlapPolicy::Coalesce),
        (LoopRunMode::Scheduled, OverlapPolicy::Skip),
        (LoopRunMode::Scheduled, OverlapPolicy::Allow),
        (LoopRunMode::Manual, OverlapPolicy::Coalesce),
    ] {
        for named in [true, false] {
            let root = tempfile::tempdir().unwrap();
            record_room(root.path()).unwrap();
            let catalog = TaskCatalog::load(Some(root.path())).unwrap();
            let mut fire = backlog_fire(root.path(), &catalog);
            fire.core.mode = mode;
            fire.core.entry.overlap = Some(policy);
            let path = fire.core.fire_run_lock_path().unwrap();
            std::fs::write(
                &path,
                if named {
                    serde_json::to_vec(&holder).unwrap()
                } else {
                    Vec::new()
                },
            )
            .unwrap();
            let lock = File::open(&path).unwrap();
            lock.try_lock().unwrap();
            let finished = fire.core.prepare_run_lock().unwrap().unwrap();
            let value = serde_json::to_value(&finished.record).unwrap();
            let TaskFireNotice::Overlap { detail } = finished.notice else {
                panic!("expected overlap notice");
            };
            actual.push((value["holder"].clone(), value["error"].clone(), detail));
            let suffix = if mode == LoopRunMode::Scheduled && policy == OverlapPolicy::Coalesce {
                assert_eq!(finished.record.result, LoopRunResult::Deferred);
                "waiting"
            } else {
                assert_eq!(finished.record.result, LoopRunResult::Overlapped);
                "skipped"
            };
            expected.push((
                if named {
                    serde_json::to_value(holder).unwrap()
                } else {
                    serde_json::Value::Null
                },
                serde_json::json!(format!("previous run still active — {suffix}")),
                if named {
                    Some(format!(
                        "previous run still active (pid 42424, started 25m ago) — {suffix}"
                    ))
                } else if suffix == "waiting" {
                    Some("previous run still active — waiting".into())
                } else {
                    None
                },
            ));
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn vanished_delivery_root_still_resolves_and_finds_no_active_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("vanished");
    std::fs::create_dir(&root).unwrap();
    record_room(&root).unwrap();
    std::fs::remove_dir(&root).unwrap();
    let entry = TaskEntry {
        root: root.clone(),
        ..TaskEntry::default()
    };
    let target = TaskTarget {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        session: "session".into(),
        handle: "@claude".to_owned(),
    };

    FireScope::resolve(&entry, &target).expect("resolve persisted delivery root");

    assert!(
        in_flight_run("vanished-root", &root)
            .expect("probe the vanished root's run lock")
            .is_none()
    );
}

#[test]
fn deadline_expiry_uses_injected_time() {
    let now = Timestamp::from_second(200_000).expect("now");
    let expired = TaskEntry {
        deadline: Some(Timestamp::from_second(199_999).expect("deadline")),
        ..TaskEntry::default()
    };

    assert!(deadline_expired_at(&expired, now));
}

#[test]
fn check_polarity_truth_table() {
    let outcome =
        |passed, timed_out, code| CheckOutcome::new(passed, timed_out, String::new(), code);
    let passed = outcome(true, false, Some(0));
    let failed = outcome(false, false, Some(1));
    let timed_out = outcome(false, true, None);

    assert!(!polarity_fires(Some(CheckOn::Fail), &passed));
    assert!(polarity_fires(Some(CheckOn::Fail), &failed));
    assert!(polarity_fires(Some(CheckOn::Fail), &timed_out));
    assert!(polarity_fires(Some(CheckOn::Success), &passed));
    assert!(!polarity_fires(Some(CheckOn::Success), &failed));
    assert!(!polarity_fires(Some(CheckOn::Success), &timed_out));
}

#[test]
fn a_scheduled_gate_skip_removes_a_fire_at_row_and_leaves_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    record_room(dir.path()).unwrap();
    let state = StatePaths::for_project_root(dir.path()).unwrap();
    use LoopRunResult::{AccountSkipped, SurplusSkipped};
    for (name, fire_at, mode, result, kept) in [
        (
            "after-reset",
            true,
            LoopRunMode::Scheduled,
            SurplusSkipped,
            false,
        ),
        (
            "pinned",
            true,
            LoopRunMode::Scheduled,
            AccountSkipped,
            false,
        ),
        (
            "recurring",
            false,
            LoopRunMode::Scheduled,
            SurplusSkipped,
            true,
        ),
        (
            "manual-run",
            true,
            LoopRunMode::Manual,
            SurplusSkipped,
            true,
        ),
    ] {
        let entry = TaskEntry {
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            root: dir.path().to_path_buf(),
            cron: (!fire_at).then(|| "0 * * * *".to_owned()),
            fire_at: fire_at.then_some(Timestamp::UNIX_EPOCH),
            ..TaskEntry::default()
        };
        crate::harness::schedule::instances::insert(&state, name, &entry).unwrap();
        let catalog = TaskCatalog::load(Some(dir.path())).unwrap();
        let mut fire = skipped_fire(name, &catalog, None);
        fire.core.mode = mode;
        let finished = fire.core.record_gate(result, "no surplus".to_owned());
        assert_eq!(finished.record.result, result, "{name}");
        assert!(
            matches!(finished.notice, TaskFireNotice::Gate { .. }),
            "{name}"
        );
        assert_eq!(
            crate::harness::schedule::instances::load_from(&state.root)
                .0
                .contains_key(name),
            kept,
            "{name}"
        );
    }
}

fn skipped_fire<'a>(
    name: &str,
    catalog: &'a TaskCatalog,
    signal: Option<TriggerSignal>,
) -> TaskFire<'a> {
    let task = catalog
        .visible()
        .get(name)
        .cloned()
        .expect("loaded fixture");
    TaskFire::new(
        name,
        task,
        catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        signal,
        Instant::now(),
    )
    .expect("construct task fire")
}

#[test]
fn check_room_hook_precedes_the_run_and_carries_the_rows_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let project_root = dir.path().canonicalize().unwrap();
    record_room(&project_root).unwrap();
    let catalog = TaskCatalog::load(Some(&project_root)).unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let worktree_root = worktree.path().canonicalize().unwrap();
    let entry = TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: project_root.clone(),
        dir: Some(worktree_root.clone()),
        cron: Some("* * * * *".to_owned()),
        ..TaskEntry::default()
    };
    let mut fire = TaskFire::new(
        "room-check",
        LoadedTask::new("room-check", entry, catalog::TaskSource::Config),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    let mut calls = 0;
    let TaskFirePlan::Done(done) = fire
        .prepare(
            &mut |root| {
                calls += 1;
                assert_eq!(root, &project_root);
                Ok(())
            },
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        )
        .unwrap()
    else {
        panic!("a check row starts a workflow run")
    };
    assert_eq!(calls, 1);
    assert_eq!(done.record.result, LoopRunResult::Launched);
    let state = StatePaths::for_project_root(&project_root).unwrap();
    let run = crate::store::workflow_run::list(&state)
        .unwrap()
        .into_iter()
        .find(|run| done.record.run_id.as_deref() == Some(run.id.as_str()))
        .expect("the launched run is recorded");
    assert!(
        matches!(&run.starter, crate::store::workflow_run::Starter::Task { task, .. } if task == "room-check"),
        "{:?}",
        run.starter
    );
    assert_eq!(
        run.checkout, worktree_root,
        "the row's dir is the run's checkout"
    );
}

#[test]
fn check_room_hook_is_after_lock_and_deadline_and_records_failure() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = TaskCatalog::load(Some(dir.path())).unwrap();
    let entry = TaskEntry {
        args: vec!["touch".to_owned(), "check-ran".to_owned()],
        timeout: Some("1m".to_owned()),
        root: dir.path().to_path_buf(),
        cron: Some("* * * * *".to_owned()),
        ..TaskEntry::default()
    };
    let make_fire = |entry: TaskEntry| {
        let mut fire = TaskFire::new(
            "room-gates",
            LoadedTask::new("room-gates", entry, catalog::TaskSource::Config),
            &catalog,
            LoopRunMode::Manual,
            Timestamp::now(),
            Arc::new(MachineConfig::default()),
            None,
            Instant::now(),
        )
        .unwrap();
        fire.core.run_lock_path = |file, entry| {
            let runtime =
                RuntimePaths::under(WorkspaceId::from_project_root(&entry.root), &entry.root)?;
            Ok(runtime.lock_path(file))
        };
        fire
    };
    let mut fire = make_fire(entry.clone());
    let error = fire
        .prepare(
            &mut |_| bail!("room unavailable"),
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        )
        .unwrap_err();
    let mut overlap = make_fire(entry.clone());
    assert!(matches!(
        overlap
            .prepare(
                &mut |_| panic!("lock refuses before room birth"),
                &mut crate::launcher::workflow_start::start_task_command,
                &mut |_, _, _| {},
            )
            .unwrap(),
        TaskFirePlan::Done(done) if done.record.result == LoopRunResult::Overlapped
    ));
    drop(overlap);
    assert_eq!(
        fire.finish_error(&error).record.result,
        LoopRunResult::Errored
    );
    drop(fire);
    let mut expired = make_fire(TaskEntry {
        deadline: Some(Timestamp::UNIX_EPOCH),
        ..entry.clone()
    });
    assert!(matches!(
        expired
            .prepare(
                &mut |_| panic!("expired before room birth"),
                &mut crate::launcher::workflow_start::start_task_command,
                &mut |_, _, _| {},
            )
            .unwrap(),
        TaskFirePlan::Done(done) if done.record.result == LoopRunResult::Expired
    ));
    assert!(!dir.path().join("check-ran").exists());

    drop(expired);
    let vanished = dir.path().join("vanished-worktree");
    std::fs::create_dir(&vanished).unwrap();
    let mut fire = make_fire(TaskEntry {
        dir: Some(vanished.clone()),
        ..entry
    });
    std::fs::remove_dir(&vanished).unwrap();
    let error = fire
        .prepare(
            &mut |_| Ok(()),
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        )
        .unwrap_err();
    assert!(
        format!("{error:#}").contains(&vanished.to_string_lossy().to_string()),
        "{error:#}"
    );
    assert_eq!(
        fire.finish_error(&error).record.result,
        LoopRunResult::Errored
    );
    assert!(!dir.path().join("check-ran").exists());
}

#[test]
fn condition_evidence_reaches_prompt_and_terminal_record() {
    let entry = TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["team.stage=Done".to_owned()]),
        repeat: true,
        ..TaskEntry::default()
    };
    let catalog = TaskCatalog::load(None).unwrap();
    let evidence = crate::harness::when::ConditionEvidence {
        since: None,
        when: "team.stage=Done".to_owned(),
        hold: Some("30m".to_owned()),
        held_ms: 1_800_000,
        readings: std::collections::BTreeMap::from([
            ("ci.log".to_owned(), Some("red\nlog".to_owned())),
            ("pr.state".to_owned(), None),
            ("team.stage".to_owned(), Some("Done".to_owned())),
        ]),
    };
    let mut fire = TaskFire::new(
        "ship",
        LoadedTask::new("ship", entry, catalog::TaskSource::Config),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap()
    .with_condition(Some(evidence.clone()));
    assert_eq!(
        fire.core
            .effect_prompt(fire.core.entry.prompt.clone().unwrap_or_default()),
        "Rule `ship` fired here. ci.log: \"red\\nlog\" · pr.state: unknown · team.stage: Done"
    );
    let record = fire.core.terminal_record(LoopRunResult::Completed);
    assert_eq!(
        record.kind,
        Some(crate::harness::schedule::TaskKind::Routine)
    );
    assert_eq!(
        serde_json::to_value(&record).unwrap()["condition"],
        serde_json::to_value(&evidence).unwrap()
    );
    fire.core.condition = None;
    assert_eq!(
        fire.core
            .effect_prompt(fire.core.entry.prompt.clone().unwrap_or_default()),
        "",
        "no evidence, no trigger text"
    );
}

fn git_in(dir: &Path, args: &[&str]) {
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap()
            .success(),
        "git {args:?}"
    );
}

fn seed_deploy_trigger(root: &Path, task: &TaskId, env: &str, arrived_at: Timestamp) {
    let paths = StatePaths::for_project_root(root).unwrap();
    crate::disk::atomic::write_temp_then_rename(
        &backlog::path(&paths),
        &serde_json::json!({"version": 1, "tasks": {task.as_str(): {"triggers": [{
            "arrived_at": arrived_at,
            "signal": {"name": "deploy.done", "payload": {"env": env}},
            "absorbed": 0
        }]}}}),
    )
    .unwrap();
}

#[derive(Clone, Copy, PartialEq)]
enum TriggerSwitch {
    None,
    RunLock,
    Reconcile,
}

/// Fires a command row on a `deploy.done {"env":"b"}` arrival and checks that the run's fire
/// evidence, which its command reads as `RIMZ_LOOP_TRIGGER`, names the trigger its record names:
/// `env` is the payload the fire serves.
fn assert_sealed_evidence_names_the_served_trigger(name: &str, switch: TriggerSwitch, env: &str) {
    let root = tempfile::tempdir().unwrap();
    record_room(root.path()).unwrap();
    let catalog = TaskCatalog::load(Some(root.path())).unwrap();
    let now = Timestamp::now();
    let overlap = match switch {
        TriggerSwitch::Reconcile => OverlapPolicy::Coalesce,
        TriggerSwitch::None | TriggerSwitch::RunLock => OverlapPolicy::Queue,
    };
    let mut fire = TaskFire::new(
        name,
        LoadedTask::new(
            name,
            TaskEntry {
                root: root.path().to_owned(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                signal: Some("deploy.done".into()),
                repeat: true,
                overlap: Some(overlap),
                ..Default::default()
            },
            catalog::TaskSource::Instance,
        ),
        &catalog,
        LoopRunMode::Scheduled,
        now,
        Arc::new(MachineConfig::default()),
        Some(
            serde_json::from_value(serde_json::json!({
                "name": "deploy.done", "source": "cli", "payload": {"env": "b"}
            }))
            .unwrap(),
        ),
        Instant::now(),
    )
    .unwrap();
    let at = |offset: i64| Timestamp::from_second(now.as_second() + offset).unwrap();
    let task = fire.core.task_id.clone();
    if switch == TriggerSwitch::RunLock {
        seed_deploy_trigger(root.path(), &task, "a", at(-1));
    }
    let plan = fire
        .prepare(
            &mut |_| {
                if switch == TriggerSwitch::Reconcile {
                    seed_deploy_trigger(root.path(), &task, "c", at(1));
                }
                Ok(())
            },
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        )
        .unwrap_or_else(|error| panic!("TaskFire::prepare: {error:#}"));
    let TaskFirePlan::Done(done) = plan else {
        panic!("expected TaskFirePlan::Done")
    };
    assert_eq!(
        done.record.result,
        LoopRunResult::Launched,
        "{:?}",
        done.record
    );
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let run = crate::store::workflow_run::list(&state)
        .unwrap()
        .into_iter()
        .find(|run| done.record.run_id.as_deref() == Some(run.id.as_str()))
        .expect("created workflow run");
    let crate::store::workflow_run::Starter::Task { evidence, .. } = run.starter else {
        panic!("the fire starts the run: {:?}", run.starter)
    };
    let evidence = evidence.unwrap_or_default();
    let signal = done.record.signal.as_ref().unwrap();
    let shown = format!("sealed evidence:\n{evidence}\nrecord signal: {signal:?}");
    assert_eq!(signal.payload["env"], env, "{shown}");
    assert_eq!(
        done.record.absorbed,
        u64::from(switch == TriggerSwitch::Reconcile),
        "{shown}"
    );
    assert_eq!(
        evidence,
        format!("Rule `{name}` fired here. deploy.done · env: {env}"),
        "{shown}"
    );
}

#[test]
fn a_queued_fire_seals_the_evidence_of_the_waiting_trigger_it_serves() {
    let name = "harness::schedule::runner::tests::a_queued_fire_seals_the_evidence_of_the_waiting_trigger_it_serves";
    if super::super::test_homes::reexec_with_private_homes(name) {
        return;
    }
    assert_sealed_evidence_names_the_served_trigger("queued", TriggerSwitch::RunLock, "a");
}

#[test]
fn a_coalesced_fire_seals_the_evidence_of_the_newer_trigger_it_serves() {
    let name = "harness::schedule::runner::tests::a_coalesced_fire_seals_the_evidence_of_the_newer_trigger_it_serves";
    if super::super::test_homes::reexec_with_private_homes(name) {
        return;
    }
    assert_sealed_evidence_names_the_served_trigger("coalesced", TriggerSwitch::Reconcile, "c");
}

#[test]
fn a_fire_with_nothing_waiting_seals_the_evidence_of_its_arrival() {
    let name = "harness::schedule::runner::tests::a_fire_with_nothing_waiting_seals_the_evidence_of_its_arrival";
    if super::super::test_homes::reexec_with_private_homes(name) {
        return;
    }
    assert_sealed_evidence_names_the_served_trigger("arrival", TriggerSwitch::None, "b");
}

/// Every fire's mark names its run and who booked the row, so the sidebar's bookings lane can
/// rebuild a booked launch's fired entry once the fire consumed the row; only a row that dedupes
/// its checkout marks it held.
#[test]
fn a_fire_mark_names_its_run_and_its_booker() {
    let launch = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();
    let booker = crate::agents::LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "booker".into(),
    };
    let cases: [(&str, TaskEntry, bool); 5] = [
        (
            "booked",
            TaskEntry {
                args: launch(&["rimz", "agents", "coder", "go"]),
                booked_by: vec![booker.clone()],
                ..TaskEntry::default()
            },
            false,
        ),
        (
            "deduped",
            TaskEntry {
                args: launch(&["true"]),
                once_per_checkout: Some(true),
                ..TaskEntry::default()
            },
            true,
        ),
        (
            "unbooked",
            TaskEntry {
                args: launch(&["rimz", "agents", "coder", "go"]),
                ..TaskEntry::default()
            },
            false,
        ),
        (
            "not-a-launch",
            TaskEntry {
                args: launch(&["true"]),
                booked_by: vec![booker.clone()],
                ..TaskEntry::default()
            },
            false,
        ),
        (
            "repeating",
            TaskEntry {
                args: launch(&["rimz", "teams", "forge"]),
                booked_by: vec![booker],
                when: Some(vec!["pr=open".to_owned()]),
                repeat: true,
                ..TaskEntry::default()
            },
            false,
        ),
    ];
    for (name, entry, dedupes) in cases {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        record_room(&root).unwrap();
        let catalog = TaskCatalog::load(Some(&root)).unwrap();
        let entry = TaskEntry {
            root: root.clone(),
            timeout: Some("1m".to_owned()),
            fire_at: entry.when.is_none().then(Timestamp::now),
            ..entry
        };
        let fire = TaskFire::new(
            name,
            LoadedTask::new(name, entry, catalog::TaskSource::Instance),
            &catalog,
            LoopRunMode::Scheduled,
            Timestamp::now(),
            Arc::new(MachineConfig::default()),
            None,
            Instant::now(),
        )
        .unwrap();
        let run = crate::ids::WorkflowRunId::new();
        let (fire_id, _) = fire.core.open_fire(&mut |_, _, _| {}).unwrap();
        assert_eq!(
            fire.core
                .note_launched(&fire_id, Some(&run), Timestamp::now()),
            None,
            "{name}"
        );
        let records = task_record::load().unwrap();
        let mark = &records.get(&fire.core.task_id).unwrap().marks[&fire.core.launch_checkout()];
        assert_eq!(
            (&mark.fire, mark.run.as_ref(), &mark.booked_by, mark.once),
            (&fire_id, Some(&run), &fire.core.entry.booked_by, dedupes),
            "{name}"
        );
    }
}

/// A wake prepared before a swap goes to the session holding the agent when
/// it is sent: the provisional replacement by its own name, then the session
/// it registers as. An older target naming the first session follows too.
#[test]
fn a_prepared_delivery_resolves_its_holder_when_sent() {
    let dir = tempfile::tempdir().unwrap();
    let target = |session: &str| TaskTarget {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        session: session.into(),
        handle: "@stored".to_owned(),
    };
    let prepared = |session: &str| PreparedDelivery {
        root: dir.path().to_owned(),
        target: target(session),
        prompt: "wake".to_owned(),
        supersedes: Vec::new(),
        intent: DeliveryIntent::SelfWait,
    };
    let holder = |session: &str| {
        let holder = prepared(session).holder().unwrap().expect("a holder");
        (holder.session.to_string(), holder.handle)
    };
    let mut seen = Vec::new();
    super::super::tests::swapped_store_with(dir.path(), |stage| {
        seen.push((stage.to_owned(), holder("launch_a")));
    });
    seen.push(("registered s2".to_owned(), holder("launch_a")));
    seen.push(("older target".to_owned(), holder("s1")));
    let expected = [
        ("starting", "launch_a", "@coder"),
        ("fresh", "launch_a", "@coder"),
        ("registered", "s1", "@stored"),
        ("bound", "launch_b", "@coder"),
        ("registered s2", "s2", "@stored"),
        ("older target", "s2", "@stored"),
    ]
    .map(|(stage, session, handle)| (stage.to_owned(), (session.to_owned(), handle.to_owned())));
    assert_eq!(seen, expected);
}

/// A fire of a launch task named uniquely, so the shared unit-test home's machine records
/// never collide; `kind` and `target` are its declared launch.
fn launch_fire<'a>(
    root: &Path,
    catalog: &'a TaskCatalog,
    entry: TaskEntry,
    mode: LoopRunMode,
) -> TaskFire<'a> {
    let name = format!("launch-{}", TaskId::new().short());
    let entry = TaskEntry {
        root: root.to_owned(),
        cron: Some("0 * * * *".into()),
        ..entry
    };
    TaskFire::new(
        name.clone(),
        LoadedTask::new(&name, entry, catalog::TaskSource::Instance),
        catalog,
        mode,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap()
}

fn agent_entry() -> TaskEntry {
    TaskEntry {
        kind: Some(LaunchKind::Agent),
        target: Some("worker".to_owned()),
        args: vec!["-p".to_owned(), "go".to_owned()],
        ..TaskEntry::default()
    }
}

/// A launch mark for `fire` in `checkout`, open, its processes gone.
/// A workflow fire whose launch child exited 0 published its run (`rimz workflow run` returns
/// only after `create`), even when the run has left the live directory before the fire reads:
/// `launched` with the run the child printed.
#[test]
fn a_workflow_launch_that_exited_0_is_launched_wherever_its_run_is() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git_in(&root, &["init", "-q", "-b", "main"]);
    git_in(&root, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let root = root.canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let mut fire = launch_fire(
        &root,
        &catalog,
        TaskEntry {
            kind: Some(LaunchKind::Workflow),
            target: Some("smoke".to_owned()),
            ..TaskEntry::default()
        },
        LoopRunMode::Scheduled,
    );
    let (fire_id, _) = fire.core.open_fire(&mut |_, _, _| {}).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();
    let run = crate::ids::WorkflowRunId::new();
    let plan = fire
        .core
        .launch_outcome(
            LaunchKind::Workflow,
            &state,
            fire_id,
            super::super::launch::Ended::Exited {
                code: Some(0),
                tail: String::new(),
                run: Some(run.clone()),
            },
        )
        .unwrap();
    let TaskFirePlan::Done(done) = plan else {
        panic!("expected TaskFirePlan::Done")
    };
    assert_eq!(
        done.record.result,
        LoopRunResult::Launched,
        "{:?}",
        done.record
    );
    assert_eq!(done.record.run_id.as_deref(), Some(run.as_str()));
}

/// The `canceled` row a stop appends carries the task id its key binds, and settles that
/// task's open launch mark, never another task's of the same name.
/// A manual fire whose processes died is settled by the pass as the manual fire it was, so it
/// is never read as a scheduled attempt.
#[test]
fn a_dead_manual_fire_settles_as_a_manual_row() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let fire = launch_fire(&root, &catalog, agent_entry(), LoopRunMode::Manual);
    let (fire_id, _) = fire.core.open_fire(&mut |_, _, _| {}).unwrap();
    task_record_store::mutate(|records| {
        for mark in records
            .get_mut(&fire.core.task_id)
            .unwrap()
            .marks
            .values_mut()
        {
            mark.opener = None;
        }
    })
    .unwrap();
    assert_eq!(run_log::settle_open_fires(&root, &mut |_, _, _| {}), 1);
    let rows = run_log::task_records(&logs_dir(), &fire.core.task_id, None);
    let row = rows
        .iter()
        .find(|row| row.fire.as_ref() == Some(&fire_id))
        .unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(row.mode, Some(LoopRunMode::Manual), "{row:?}");
}

/// A scheduled `-p` agent fire stamps its task's launch proof at the fire, so a clock pass
/// that reads it before the settle pass sees the attempt.
#[test]
fn a_scheduled_agent_fire_leaves_its_attempt_proof_at_the_fire() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let mut fire = launch_fire(&root, &catalog, agent_entry(), LoopRunMode::Scheduled);
    let (fire_id, _) = fire.core.open_fire(&mut |_, _, _| {}).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();
    let since = fire.core.now;
    let plan = fire
        .core
        .launch_outcome(
            LaunchKind::Agent,
            &state,
            fire_id,
            super::super::launch::Ended::Published(RunId::new()),
        )
        .unwrap();
    assert!(matches!(plan, TaskFirePlan::Done(_)));
    let key = fire.core.task.key(&fire.core.name);
    assert!(fires::scheduled_since(&key, None, since).unwrap());
}

/// A fire that displaces its checkout's open mark whose processes died settles that mark
/// first, so its outcome and strike are kept.
#[test]
fn a_fire_settles_the_dead_mark_it_displaces() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let fire = launch_fire(&root, &catalog, agent_entry(), LoopRunMode::Scheduled);
    let old = FireId::new(&fire.core.task_id);
    task_record_store::mutate(|records| {
        records
            .get_mut(&fire.core.task_id)
            .unwrap()
            .marks
            .insert(fire.core.launch_checkout(), dead_mark(old.clone(), false));
    })
    .unwrap();
    let (fresh, _) = fire.core.open_fire(&mut |_, _, _| {}).unwrap();
    assert_ne!(fresh, old);
    let rows = run_log::task_records(&logs_dir(), &fire.core.task_id, None);
    assert!(
        rows.iter()
            .any(|row| row.fire.as_ref() == Some(&old) && row.result == LoopRunResult::Errored),
        "{rows:?}"
    );
    let records = task_record::load().unwrap();
    assert_eq!(records.get(&fire.core.task_id).unwrap().strikes, 1);
}

/// A fire that withdrew its mark after a settle read it, as a failed launch spawn does, gets no
/// row and no strike from that settle.
#[test]
fn a_settle_of_a_withdrawn_mark_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let fire = launch_fire(&root, &catalog, agent_entry(), LoopRunMode::Scheduled);
    let (fire_id, displaced) = fire.core.open_fire(&mut |_, _, _| {}).unwrap();
    let read = dead_mark(fire_id.clone(), false);
    fires::withdraw(&fire_id, displaced).unwrap();
    let binding = fire.core.task.binding(&fire.core.name);
    run_log::settle_displaced(&root, &binding, &read, &mut |_, _, _| {});
    let rows = run_log::task_records(&logs_dir(), &fire.core.task_id, None);
    assert!(rows.is_empty(), "{rows:?}");
    let records = task_record::load().unwrap();
    assert_eq!(records.get(&fire.core.task_id).unwrap().strikes, 0);
}

/// A command fire whose checkout is gone, its own `dir` or a scheduler's, leaves that checkout's
/// mark as it found it: none, or an earlier fire's, settled or open.
#[test]
fn a_command_fire_whose_checkout_is_gone_leaves_its_mark_as_found() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let gone = root.join("gone");
    let mut outcomes = Vec::new();
    for each_worktree in [false, true] {
        for found in [None, Some(Some(LoopRunResult::Errored)), Some(None)] {
            let mut fire = launch_fire(
                &root,
                &catalog,
                TaskEntry {
                    args: vec!["true".to_owned()],
                    timeout: Some("1m".to_owned()),
                    dir: (!each_worktree).then(|| gone.clone()),
                    each_worktree,
                    ..TaskEntry::default()
                },
                LoopRunMode::Scheduled,
            )
            .with_checkout(each_worktree.then(|| gone.clone()));
            let task = fire.core.task_id.clone();
            let marks = || {
                task_record::load()
                    .unwrap()
                    .get(&task)
                    .unwrap()
                    .marks
                    .clone()
            };
            if let Some(result) = found {
                let mark = FireMark {
                    result,
                    ..dead_mark(FireId::new(&task), false)
                };
                task_record_store::mutate(|records| {
                    let record = records.get_mut(&task).unwrap();
                    record.marks.insert(gone.clone(), mark);
                })
                .unwrap();
            }
            let before = marks();
            let error = fire
                .prepare(
                    &mut |_| Ok(()),
                    &mut crate::launcher::workflow_start::start_task_command,
                    &mut |_, _, _| {},
                )
                .unwrap_err();
            let error = format!("{error:#}");
            outcomes.push((
                each_worktree,
                found,
                error.contains("task checkout"),
                marks() == before,
            ));
        }
    }
    assert!(
        outcomes.iter().all(|case| case.2 && case.3),
        "(each worktree, found, refused, mark kept): {outcomes:?}"
    );
}

/// A fire opens its mark on the task id it cached at its start: a rename mid-fire mints no
/// second id.
#[test]
fn a_fire_opens_its_mark_on_its_cached_task_id() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let fire = launch_fire(&root, &catalog, agent_entry(), LoopRunMode::Scheduled);
    task_record_store::mutate(|records| {
        records.get_mut(&fire.core.task_id).unwrap().binding.name =
            format!("{}-renamed", fire.core.name);
    })
    .unwrap();
    let (fire_id, _) = fire.core.open_fire(&mut |_, _, _| {}).unwrap();
    assert_eq!(fire_id.task(), fire.core.task_id);
    let records = task_record::load().unwrap();
    assert!(
        records
            .get(&fire.core.task_id)
            .unwrap()
            .marks
            .contains_key(&fire.core.launch_checkout())
    );
}

/// A workflow task placed with `-w` is held by a hand-started run of its workflow in that
/// worktree, not by one at the project root.
#[test]
fn a_placed_workflow_task_sees_a_hand_started_run_in_its_worktree() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let fire = launch_fire(
        &root,
        &catalog,
        TaskEntry {
            kind: Some(LaunchKind::Workflow),
            target: Some("smoke".to_owned()),
            worktree: Some("deps".to_owned()),
            ..TaskEntry::default()
        },
        LoopRunMode::Scheduled,
    );
    let tree =
        crate::worktree::worktree_path(&root, &MachineConfig::default().agents.worktree, "deps")
            .unwrap();
    let start = |scope: &Path| {
        let run = crate::store::workflow_run::Record {
            origin: crate::store::workflow_run::Origin::Name("smoke".to_owned()),
            ..crate::store::workflow_run::Record::sample(crate::ids::WorkflowRunId::new(), scope)
        };
        let paths = state.workflow_run(&run.id);
        std::fs::create_dir_all(&paths.home).unwrap();
        std::fs::write(&paths.record, serde_json::to_vec(&run).unwrap()).unwrap();
        run.id
    };
    start(&root);
    assert!(
        fire.core
            .hand_started_run(&state, "smoke")
            .unwrap()
            .is_none()
    );
    std::fs::create_dir_all(&tree).unwrap();
    let held = start(&tree.canonicalize().unwrap());
    assert_eq!(
        fire.core
            .hand_started_run(&state, "smoke")
            .unwrap()
            .map(|run| run.id),
        Some(held)
    );
}

#[cfg(unix)]
#[test]
fn hand_started_run_matches_symlink_alias_to_trusted_repo_workflow_only() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();
    let repo_dir = root.join(".rimz/workflows/deploy");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(
        repo_dir.join("workflow.js"),
        "export const meta = { name: 'deploy', description: 'repo' }\nexport default () => 1\n",
    )
    .unwrap();
    let alias = root.join(".rimz/workflows/ship-alias");
    std::os::unix::fs::symlink(&repo_dir, &alias).unwrap();

    let run = crate::store::workflow_run::Record {
        origin: crate::store::workflow_run::Origin::Name("ship-alias".to_owned()),
        ..crate::store::workflow_run::Record::sample(crate::ids::WorkflowRunId::new(), &root)
    };
    let paths = state.workflow_run(&run.id);
    std::fs::create_dir_all(&paths.home).unwrap();
    std::fs::write(&paths.record, serde_json::to_vec(&run).unwrap()).unwrap();

    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let fire = launch_fire(
        &root,
        &catalog,
        TaskEntry {
            kind: Some(LaunchKind::Workflow),
            target: Some("deploy".to_owned()),
            ..TaskEntry::default()
        },
        LoopRunMode::Scheduled,
    );

    // Untrusted: repo folders are held, so `deploy` and `ship-alias` do not resolve to the repo
    // directory and do not match as aliases.
    assert!(
        fire.core
            .hand_started_run(&state, "deploy")
            .unwrap()
            .is_none(),
        "untrusted repo workflow must not match through symlink alias"
    );

    // Trusted: both names resolve to the same canonical repo workflow directory.
    crate::trust::grant(&root).unwrap();
    assert_eq!(
        fire.core
            .hand_started_run(&state, "deploy")
            .unwrap()
            .map(|found| found.id),
        Some(run.id),
        "trusted repo workflow must match hand-started run via symlink alias"
    );
}

#[cfg(unix)]
#[test]
fn machine_booked_workflow_task_matches_home_hand_run_and_ignores_repo_hand_run() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::runner::tests::machine_booked_workflow_task_matches_home_hand_run_and_ignores_repo_hand_run",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();
    let home = crate::disk::paths::agents_home();
    let home_dir = home.join("workflows/deploy");
    let home_alias = home.join("workflows/alias");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::write(
        home_dir.join("workflow.js"),
        "export const meta = { name: 'deploy', description: 'home' }\nexport default () => 1\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&home_dir, &home_alias).unwrap();

    let repo_dir = root.join(".rimz/workflows/deploy");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(
        repo_dir.join("workflow.js"),
        "export const meta = { name: 'deploy', description: 'repo' }\nexport default () => 2\n",
    )
    .unwrap();
    crate::trust::grant(&root).unwrap();

    let repo_run = crate::store::workflow_run::Record {
        origin: crate::store::workflow_run::Origin::Name("deploy".to_owned()),
        ..crate::store::workflow_run::Record::sample(crate::ids::WorkflowRunId::new(), &root)
    };
    let repo_paths = state.workflow_run(&repo_run.id);
    std::fs::create_dir_all(&repo_paths.home).unwrap();
    std::fs::write(&repo_paths.record, serde_json::to_vec(&repo_run).unwrap()).unwrap();

    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let machine_fire = launch_fire(
        &root,
        &catalog,
        TaskEntry {
            kind: Some(LaunchKind::Workflow),
            target: Some("deploy".to_owned()),
            booked_tier: Some(crate::agents::WorkflowTier::Machine),
            ..TaskEntry::default()
        },
        LoopRunMode::Scheduled,
    );
    let doorway_fire = launch_fire(
        &root,
        &catalog,
        TaskEntry {
            kind: Some(LaunchKind::Workflow),
            target: Some("deploy".to_owned()),
            ..TaskEntry::default()
        },
        LoopRunMode::Scheduled,
    );

    assert_eq!(
        machine_fire
            .core
            .hand_started_run(&state, "deploy")
            .unwrap()
            .map(|found| found.id),
        None
    );
    assert_eq!(
        doorway_fire
            .core
            .hand_started_run(&state, "deploy")
            .unwrap()
            .map(|found| found.id),
        Some(repo_run.id)
    );

    let home_run = crate::store::workflow_run::Record {
        origin: crate::store::workflow_run::Origin::Name("alias".to_owned()),
        ..crate::store::workflow_run::Record::sample(crate::ids::WorkflowRunId::new(), &root)
    };
    let home_paths = state.workflow_run(&home_run.id);
    std::fs::create_dir_all(&home_paths.home).unwrap();
    std::fs::write(&home_paths.record, serde_json::to_vec(&home_run).unwrap()).unwrap();

    assert_eq!(
        machine_fire
            .core
            .hand_started_run(&state, "deploy")
            .unwrap()
            .map(|found| found.id),
        Some(home_run.id)
    );
}

#[cfg(unix)]
#[test]
fn machine_booked_workflow_overlap_uses_sealed_origin_dir_when_repo_namesake_changes() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::runner::tests::machine_booked_workflow_overlap_uses_sealed_origin_dir_when_repo_namesake_changes",
    ) {
        return;
    }
    let home = crate::disk::paths::agents_home();
    let home_dir = home.join("workflows/deploy");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::write(
        home_dir.join("workflow.js"),
        "export const meta = { name: 'deploy', description: 'home' }\nexport default () => 1\n",
    )
    .unwrap();

    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();

    let home_run = crate::store::workflow_run::Record {
        origin: crate::store::workflow_run::Origin::Name("deploy".to_owned()),
        ..crate::store::workflow_run::Record::sample(crate::ids::WorkflowRunId::new(), &root)
    };
    let home_paths = state.workflow_run(&home_run.id);
    std::fs::create_dir_all(&home_paths.home).unwrap();
    std::fs::write(&home_paths.record, serde_json::to_vec(&home_run).unwrap()).unwrap();
    crate::store::workflow_run::seal(
        &home_paths.files(home_run.files).join("root"),
        &crate::store::workflow_run::Sealed {
            name: "workflow.js".to_owned(),
            origin_dir: Some(home_dir.clone()),
            directory: true,
            sealed_root: None,
            sealed_rel: None,
            tier: Some(crate::agents::WorkflowTier::Machine),
            refusal: None,
        },
        crate::store::workflow_run::SealFrom::Dir(&home_dir),
    )
    .unwrap();

    let repo_dir = root.join(".rimz/workflows/deploy");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::write(
        repo_dir.join("workflow.js"),
        "export const meta = { name: 'deploy', description: 'repo' }\nexport default () => 2\n",
    )
    .unwrap();

    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let machine_fire = launch_fire(
        &root,
        &catalog,
        TaskEntry {
            kind: Some(LaunchKind::Workflow),
            target: Some("deploy".to_owned()),
            booked_tier: Some(crate::agents::WorkflowTier::Machine),
            ..TaskEntry::default()
        },
        LoopRunMode::Scheduled,
    );
    assert_eq!(
        machine_fire
            .core
            .hand_started_run(&state, "deploy")
            .unwrap()
            .map(|found| found.id),
        Some(home_run.id.clone()),
        "held repo namesake appearing mid-run must not hide live home hand run"
    );

    crate::trust::grant(&root).unwrap();
    assert_eq!(
        machine_fire
            .core
            .hand_started_run(&state, "deploy")
            .unwrap()
            .map(|found| found.id),
        Some(home_run.id),
        "granted repo namesake appearing mid-run must not hide live home hand run"
    );

    let root_removed = tempfile::tempdir().unwrap();
    let root_removed = root_removed.path().canonicalize().unwrap();
    record_room(&root_removed).unwrap();
    let state_removed = StatePaths::for_project_root(&root_removed).unwrap();
    let repo_dir_removed = root_removed.join(".rimz/workflows/deploy");
    std::fs::create_dir_all(&repo_dir_removed).unwrap();
    std::fs::write(
        repo_dir_removed.join("workflow.js"),
        "export const meta = { name: 'deploy', description: 'repo' }\nexport default () => 2\n",
    )
    .unwrap();
    let repo_run = crate::store::workflow_run::Record {
        origin: crate::store::workflow_run::Origin::Name("deploy".to_owned()),
        ..crate::store::workflow_run::Record::sample(
            crate::ids::WorkflowRunId::new(),
            &root_removed,
        )
    };
    let repo_paths = state_removed.workflow_run(&repo_run.id);
    std::fs::create_dir_all(&repo_paths.home).unwrap();
    std::fs::write(&repo_paths.record, serde_json::to_vec(&repo_run).unwrap()).unwrap();
    crate::store::workflow_run::seal(
        &repo_paths.files(repo_run.files).join("root"),
        &crate::store::workflow_run::Sealed {
            name: "workflow.js".to_owned(),
            origin_dir: Some(repo_dir_removed.clone()),
            directory: true,
            sealed_root: Some("root".to_owned()),
            sealed_rel: None,
            tier: Some(crate::agents::WorkflowTier::Repo),
            refusal: None,
        },
        crate::store::workflow_run::SealFrom::Dir(&repo_dir_removed),
    )
    .unwrap();
    std::fs::remove_dir_all(&repo_dir_removed).unwrap();

    let catalog_removed = TaskCatalog::load(Some(&root_removed)).unwrap();
    let machine_fire_removed = launch_fire(
        &root_removed,
        &catalog_removed,
        TaskEntry {
            kind: Some(LaunchKind::Workflow),
            target: Some("deploy".to_owned()),
            booked_tier: Some(crate::agents::WorkflowTier::Machine),
            ..TaskEntry::default()
        },
        LoopRunMode::Scheduled,
    );
    assert_eq!(
        machine_fire_removed
            .core
            .hand_started_run(&state_removed, "deploy")
            .unwrap()
            .map(|found| found.id),
        None,
        "removing repo namesake mid-run must not make repo hand run overlap machine fire"
    );
}

/// A delivery fire through `prepare`, its row a `wait` with `entry`'s triggers.
fn delivery_fire<'a>(
    root: &Path,
    catalog: &'a TaskCatalog,
    entry: TaskEntry,
    signal: Option<TriggerSignal>,
) -> TaskFire<'a> {
    let name = format!("deliver-{}", TaskId::new().short());
    let entry = TaskEntry {
        root: root.to_owned(),
        wait: Some(TaskTarget {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@claude".to_owned(),
        }),
        deadline: Some(Timestamp::UNIX_EPOCH),
        ..entry
    };
    TaskFire::new(
        name.clone(),
        LoadedTask::new(&name, entry, catalog::TaskSource::Instance),
        catalog,
        LoopRunMode::Manual,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        signal,
        Instant::now(),
    )
    .unwrap()
}

/// A delivery's gates run scope, run lock, deadline, watch: each refusal wins over every later
/// one.
#[test]
fn a_delivery_gates_scope_then_run_lock_then_deadline_then_watch() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let every = || TaskEntry {
        cron: Some("0 * * * *".into()),
        ..TaskEntry::default()
    };
    let prepared = |fire: &mut TaskFire<'_>| match fire
        .prepare(
            &mut |_| Ok(()),
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        )
        .unwrap()
    {
        TaskFirePlan::Done(done) => done.record.result,
        _ => panic!("a refused delivery is done"),
    };

    for budget in [true, false] {
        let mut fire = delivery_fire(&root, &catalog, every(), None);
        if budget {
            fire.core.config = Arc::new(toml::from_str("[harness]\nbudget = \"0/day\"\n").unwrap());
        }
        let lock = fire.core.fire_run_lock_path().unwrap();
        let RunLockAttempt::Acquired(_held) = acquire_run_lock_file(&lock, None).unwrap() else {
            panic!("fixture takes lock")
        };
        let expected = if budget {
            LoopRunResult::BudgetSkipped
        } else {
            LoopRunResult::Overlapped
        };
        assert_eq!(prepared(&mut fire), expected, "budget: {budget}");
    }

    let watched = TaskEntry {
        watch: Some(crate::config::WatchSpec::Command("true".to_owned())),
        on: Some(CheckOn::Fail),
        ..TaskEntry::default()
    };
    let passed = TriggerSignal {
        name: serde_json::from_value(serde_json::json!("wait.watch")).unwrap(),
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Cli,
        watch: Some(WatchOutcome {
            verdict: crate::harness::signal::WatchVerdict::Exited {
                code: Some(0),
                elapsed_ms: 1_000,
            },
            output: String::new(),
            output_path: None,
            summary: Default::default(),
            readings: Default::default(),
            shell_status: None,
        }),
    };
    let mut fire = delivery_fire(&root, &catalog, watched, Some(passed));
    assert_eq!(prepared(&mut fire), LoopRunResult::Expired);
}

/// The history row holds SIGTERM through its write and the lease's release: a row whose
/// backlog lock fails keeps both the hold and the lease for `release_run_lock`.
#[test]
fn the_record_hold_lasts_until_the_lease_is_released() {
    for unreadable in [true, false] {
        let root = tempfile::tempdir().unwrap();
        record_room(root.path()).unwrap();
        let paths = StatePaths::for_project_root(root.path()).unwrap();
        let catalog = TaskCatalog::load(Some(root.path())).unwrap();
        let mut fire = backlog_fire(root.path(), &catalog);
        fire.core.mode = LoopRunMode::Manual;
        fire.core.entry.overlap = None;
        assert!(fire.core.prepare_run_lock().unwrap().is_none());
        if unreadable {
            let path = backlog::path(&paths);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "not json").unwrap();
        }
        fire.core
            .record_gate(LoopRunResult::Completed, "done".to_owned());
        assert_eq!(fire.core.run_lock.is_some(), unreadable, "{unreadable}");
        assert_eq!(fire.core.record_hold.is_some(), unreadable, "{unreadable}");
        fire.release_run_lock().unwrap();
        assert!(fire.core.run_lock.is_none() && fire.core.record_hold.is_none());
    }
}

#[test]
fn stale_shell_status_drops_silently_when_verdict_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let armed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let watched = TaskEntry {
        root: root.clone(),
        watch: Some(crate::config::WatchSpec::Command("true".to_owned())),
        wait: Some(TaskTarget {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@claude".to_owned(),
        }),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    let paths = StatePaths::for_project_root(&root).unwrap();
    instances::seed(&paths, "watch", &watched);
    let output_path = super::super::signal::wait_output_path(&paths, "watch", &watched);
    std::fs::create_dir_all(output_path.parent().unwrap()).unwrap();
    super::super::signal::publish_wait_verdict(
        &output_path,
        armed_at,
        &crate::harness::signal::WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 1_000,
        },
    )
    .unwrap();
    let status_signal = TriggerSignal {
        name: serde_json::from_value(serde_json::json!("shell.watch")).unwrap(),
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Watch,
        watch: Some(WatchOutcome {
            verdict: crate::harness::signal::WatchVerdict::Running { elapsed_ms: 1_000 },
            output: String::new(),
            output_path: Some(output_path),
            summary: Default::default(),
            readings: Default::default(),
            shell_status: None,
        }),
    };
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let mut fire = TaskFire::new(
        "watch".to_owned(),
        LoadedTask::new("watch", watched, catalog::TaskSource::Instance),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        Some(status_signal),
        Instant::now(),
    )
    .unwrap();
    assert!(
        matches!(
            fire.prepare(
                &mut |_| Ok(()),
                &mut crate::launcher::workflow_start::start_task_command,
                &mut |_, _, _| {},
            )
            .unwrap(),
            TaskFirePlan::Superseded
        ),
        "status fire must drop silently once terminal verdict is recorded"
    );
}

#[test]
fn terminal_watch_waits_for_in_flight_status_lock_and_delivers_promptly() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let watched = TaskEntry {
        root: root.clone(),
        watch: Some(crate::config::WatchSpec::Command("true".to_owned())),
        ..TaskEntry::default()
    };
    let terminal = TriggerSignal {
        name: serde_json::from_value(serde_json::json!("shell.watch")).unwrap(),
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Watch,
        watch: Some(WatchOutcome {
            verdict: crate::harness::signal::WatchVerdict::Exited {
                code: Some(0),
                elapsed_ms: 1_000,
            },
            output: String::new(),
            output_path: None,
            summary: Default::default(),
            readings: Default::default(),
            shell_status: None,
        }),
    };
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let mut fire = delivery_fire(&root, &catalog, watched, Some(terminal));
    let lock_path = fire.core.fire_run_lock_path().unwrap();
    let RunLockAttempt::Acquired(held) = acquire_run_lock_file(&lock_path, None).unwrap() else {
        panic!("fixture takes lock");
    };
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(held);
    });
    let plan = fire.core.prepare_run_lock().unwrap();
    releaser.join().unwrap();
    assert!(
        plan.is_none() && fire.core.run_lock.is_some(),
        "terminal watch must wait out short-lived status lock holder instead of overlapping: {plan:?}"
    );
}

#[test]
fn terminal_watch_lock_wait_gives_up_after_bound_and_preserves_verdict_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let armed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let watched = TaskEntry {
        root: root.clone(),
        watch: Some(crate::config::WatchSpec::Command("true".to_owned())),
        wait: Some(TaskTarget {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@claude".to_owned(),
        }),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    let paths = StatePaths::for_project_root(&root).unwrap();
    instances::seed(&paths, "watch", &watched);
    let output_path = super::super::signal::wait_output_path(&paths, "watch", &watched);
    std::fs::create_dir_all(output_path.parent().unwrap()).unwrap();
    let verdict = crate::harness::signal::WatchVerdict::Exited {
        code: Some(0),
        elapsed_ms: 1_000,
    };
    super::super::signal::publish_wait_verdict(&output_path, armed_at, &verdict).unwrap();
    let terminal = TriggerSignal {
        name: serde_json::from_value(serde_json::json!("shell.watch")).unwrap(),
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Watch,
        watch: Some(WatchOutcome {
            verdict: verdict.clone(),
            output: String::new(),
            output_path: Some(output_path),
            summary: Default::default(),
            readings: Default::default(),
            shell_status: None,
        }),
    };
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let mut fire = TaskFire::new(
        "watch".to_owned(),
        LoadedTask::new("watch", watched.clone(), catalog::TaskSource::Instance),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        Some(terminal),
        Instant::now(),
    )
    .unwrap();
    let lock_path = fire.core.fire_run_lock_path().unwrap();
    let RunLockAttempt::Acquired(_held) = acquire_run_lock_file(&lock_path, None).unwrap() else {
        panic!("fixture takes lock");
    };
    let bound = Duration::from_millis(150);
    let started = Instant::now();
    let done = fire.core.prepare_run_lock_within(bound).unwrap();
    let elapsed = started.elapsed();
    let Some(done) = done else {
        panic!("expected Overlapped when lock stays held past bound");
    };
    assert_eq!(done.record.result, LoopRunResult::Overlapped);
    assert!(fire.core.run_lock.is_none(), "give-up must not hold lock");
    assert!(
        elapsed >= bound,
        "give-up waited {elapsed:?}, shorter than bound {bound:?}"
    );
    // Row and recorded verdict remain intact so next-tick verdict.json recovery can deliver.
    assert!(
        instances::load_strict_from(&paths.root)
            .unwrap()
            .0
            .contains_key("watch"),
        "Overlapped terminal fire must keep instance row for verdict recovery"
    );
    assert_eq!(
        super::super::signal::read_wait_verdict(&paths, "watch", &watched),
        Some(verdict),
        "Overlapped terminal fire must keep verdict.json for host recovery"
    );
}

#[test]
fn shell_status_delivery_supersedes_earlier_parked_statuses_of_same_arming() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let paths = StatePaths::for_project_root(&root).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    let store = crate::Store::open(paths.clone(), runtime).unwrap();
    let kind = crate::ids::AgentKind::new_unchecked("claude");
    let mut registered = crate::agents::AgentLifecycleObservation::new(
        Some("session".into()),
        crate::agents::LifecycleSignal::Registered,
    );
    registered.agent_name = Some("coder".into());
    store
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: "session",
            agent_kind: kind.clone(),
            event_name: "fixture",
            observation: &registered,
            spawned_subagents: &[],
        })
        .unwrap();

    let armed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let target = TaskTarget {
        kind,
        session: "session".into(),
        handle: "@claude".to_owned(),
    };
    let watched = TaskEntry {
        root: root.clone(),
        watch: Some(crate::config::WatchSpec::Command("sleep 60".to_owned())),
        wait: Some(target.clone()),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    instances::seed(&paths, "shell-a", &watched);
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let status_signal = || TriggerSignal {
        name: serde_json::from_value(serde_json::json!("shell.shell-a")).unwrap(),
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Watch,
        watch: Some(WatchOutcome {
            verdict: crate::harness::signal::WatchVerdict::Running { elapsed_ms: 60_000 },
            output: String::new(),
            output_path: None,
            summary: Default::default(),
            readings: Default::default(),
            shell_status: None,
        }),
    };
    let make_fire = |entry: TaskEntry, signal: Option<TriggerSignal>| {
        TaskFire::new(
            "shell-a".to_owned(),
            LoadedTask::new("shell-a", entry, catalog::TaskSource::Instance),
            &catalog,
            LoopRunMode::Scheduled,
            Timestamp::now(),
            Arc::new(MachineConfig::default()),
            signal,
            Instant::now(),
        )
        .unwrap()
    };

    // Record one delivered status from an earlier arming and one from the current arming.
    let prior_arming_id = MessageId::new();
    let current_arming_id = MessageId::new();
    let mut prior_fire = make_fire(watched.clone(), Some(status_signal()));
    prior_fire.core.record_terminal_with(
        LoopRunResult::Delivered,
        LoopRunPresentation::default(),
        TaskFireNotice::None,
        Some(armed_at - jiff::SignedDuration::from_secs(10)),
        |record| {
            record.target = Some(target.handle.clone());
            record.message_id = Some(prior_arming_id);
        },
    );
    let mut current_fire = make_fire(watched.clone(), Some(status_signal()));
    current_fire.core.record_terminal_with(
        LoopRunResult::Delivered,
        LoopRunPresentation::default(),
        TaskFireNotice::None,
        Some(armed_at + jiff::SignedDuration::from_secs(10)),
        |record| {
            record.target = Some(target.handle.clone());
            record.message_id = Some(current_arming_id.clone());
        },
    );

    let prepared_supersedes = |entry: TaskEntry, signal: Option<TriggerSignal>| {
        let mut fire = make_fire(entry, signal);
        let plan = fire
            .prepare(
                &mut |_| Ok(()),
                &mut crate::launcher::workflow_start::start_task_command,
                &mut |_, _, _| {},
            )
            .unwrap();
        let TaskFirePlan::Deliver(prepared) = plan else {
            panic!("expected Deliver plan");
        };
        let supersedes = prepared.supersedes;
        fire.release_run_lock().unwrap();
        supersedes
    };

    // Newer repeating shell status supersedes only this arming's earlier status.
    assert_eq!(
        prepared_supersedes(watched.clone(), Some(status_signal())),
        vec![current_arming_id],
        "a newer shell status must supersede earlier parked statuses of the same arming only"
    );

    // Neighbouring kinds kept out: condition watch NotMet check-in and non-wait delivery.
    let condition_entry = TaskEntry {
        root: root.clone(),
        when: Some(vec!["team.stage=Review".to_owned()]),
        wait: Some(target.clone()),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    let not_met_signal = TriggerSignal {
        name: serde_json::from_value(serde_json::json!("watch.shell-a")).unwrap(),
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Watch,
        watch: Some(WatchOutcome {
            verdict: crate::harness::signal::WatchVerdict::NotMet { elapsed_ms: 60_000 },
            output: String::new(),
            output_path: None,
            summary: Default::default(),
            readings: Default::default(),
            shell_status: None,
        }),
    };
    assert!(
        prepared_supersedes(condition_entry, Some(not_met_signal)).is_empty(),
        "condition watch NotMet check-in must not supersede prior records"
    );

    assert!(
        prepared_supersedes(
            TaskEntry {
                root: root.clone(),
                cron: Some("0 * * * *".to_owned()),
                wait: Some(target),
                ..TaskEntry::default()
            },
            None,
        )
        .is_empty(),
        "non-wait delivery must not supersede prior records"
    );
}

#[test]
fn stale_shell_status_drops_silently_before_budget_scope_gate() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let armed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let watched = TaskEntry {
        root: root.clone(),
        watch: Some(crate::config::WatchSpec::Command("true".to_owned())),
        wait: Some(TaskTarget {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@claude".to_owned(),
        }),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    let paths = StatePaths::for_project_root(&root).unwrap();
    instances::seed(&paths, "watch", &watched);
    let output_path = super::super::signal::wait_output_path(&paths, "watch", &watched);
    std::fs::create_dir_all(output_path.parent().unwrap()).unwrap();
    super::super::signal::publish_wait_verdict(
        &output_path,
        armed_at,
        &crate::harness::signal::WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 1_000,
        },
    )
    .unwrap();
    let status_signal = TriggerSignal {
        name: serde_json::from_value(serde_json::json!("shell.watch")).unwrap(),
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Watch,
        watch: Some(WatchOutcome {
            verdict: crate::harness::signal::WatchVerdict::Running { elapsed_ms: 1_000 },
            output: String::new(),
            output_path: Some(output_path),
            summary: Default::default(),
            readings: Default::default(),
            shell_status: None,
        }),
    };
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let mut fire = TaskFire::new(
        "watch".to_owned(),
        LoadedTask::new("watch", watched, catalog::TaskSource::Instance),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(toml::from_str("[harness]\nbudget = \"0/day\"\n").unwrap()),
        Some(status_signal),
        Instant::now(),
    )
    .unwrap();
    let plan = fire
        .prepare(
            &mut |_| Ok(()),
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        )
        .unwrap();
    assert!(
        matches!(plan, TaskFirePlan::Superseded),
        "stale status must drop silently before budget scope gate, got: {:?}",
        match plan {
            TaskFirePlan::Done(done) => format!("Done({:?})", done.record.result),
            TaskFirePlan::Superseded => "Superseded".to_owned(),
            _ => "other".to_owned(),
        }
    );
    assert!(
        run_log::task_records(&logs_dir(), &fire.core.task_id, Some(&root)).is_empty(),
        "stale status must not record a BudgetSkipped run-log row"
    );
}

#[test]
fn dead_fire_strike_out_notifies_once_through_settle_open_fires_and_displacement() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();
    let entry = TaskEntry {
        max_strikes: Some(1),
        root: root.clone(),
        cron: Some("0 * * * *".into()),
        ..agent_entry()
    };

    // Case 1: settle_open_fires strikes out a dead mark and notifies once.
    let settle_name = format!("settle-{}", TaskId::new().short());
    instances::insert(&state, &settle_name, &entry).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let fire = TaskFire::new(
        settle_name.clone(),
        LoadedTask::new(&settle_name, entry.clone(), catalog::TaskSource::Instance),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    fire.core.open_fire(&mut |_, _, _| {}).unwrap();
    task_record_store::mutate(|records| {
        for mark in records
            .get_mut(&fire.core.task_id)
            .unwrap()
            .marks
            .values_mut()
        {
            mark.opener = None;
        }
    })
    .unwrap();
    let mut notices = Vec::new();
    let settled = run_log::settle_open_fires(&root, &mut |task, path, count| {
        notices.push((task.to_owned(), path.to_path_buf(), count));
    });
    assert_eq!(settled, 1);
    assert_eq!(notices, vec![(settle_name, root.clone(), 1)]);
    assert_eq!(
        run_log::settle_open_fires(&root, &mut |task, path, count| {
            notices.push((task.to_owned(), path.to_path_buf(), count));
        }),
        0
    );
    assert_eq!(notices.len(), 1, "{notices:?}");

    // Case 2: open_fire displacing a dead mark strikes out and notifies once.
    let displace_name = format!("displace-{}", TaskId::new().short());
    instances::insert(&state, &displace_name, &entry).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let fire = TaskFire::new(
        displace_name.clone(),
        LoadedTask::new(&displace_name, entry, catalog::TaskSource::Instance),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    let old = FireId::new(&fire.core.task_id);
    task_record_store::mutate(|records| {
        records
            .get_mut(&fire.core.task_id)
            .unwrap()
            .marks
            .insert(fire.core.launch_checkout(), dead_mark(old, false));
    })
    .unwrap();
    let mut displaced_notices = Vec::new();
    fire.core
        .open_fire(&mut |task, path, count| {
            displaced_notices.push((task.to_owned(), path.to_path_buf(), count));
        })
        .unwrap();
    assert_eq!(displaced_notices, vec![(displace_name, root, 1)]);
}

#[test]
fn prepare_shell_uses_passed_start_command_and_withdraws_mark_on_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let mut fire = launch_fire(
        &root,
        &catalog,
        TaskEntry {
            args: vec!["echo".to_owned(), "hi".to_owned()],
            timeout: Some("3m".to_owned()),
            ..TaskEntry::default()
        },
        LoopRunMode::Scheduled,
    );
    let task_id = fire.core.task_id.clone();
    let mut seen = Vec::new();
    let err = fire
        .prepare(
            &mut |_| Ok(()),
            &mut |cmd| {
                seen.push((
                    cmd.checkout.clone(),
                    cmd.timeout.clone(),
                    cmd.command.clone(),
                ));
                bail!("start refused")
            },
            &mut |_, _, _| {},
        )
        .unwrap_err();
    assert_eq!(format!("{err:#}"), "start refused");
    assert_eq!(
        seen,
        vec![(root, "3m".to_owned(), "exec echo hi".to_owned())]
    );
    let records = task_record::load().unwrap();
    let marks = &records.get(&task_id).unwrap().marks;
    assert!(
        marks.is_empty(),
        "failed start must withdraw its mark: {marks:?}"
    );
}

#[test]
fn dead_mark_settled_as_launched_returns_already_launched_and_error_frees_checkout() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::runner::tests::dead_mark_settled_as_launched_returns_already_launched_and_error_frees_checkout",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();

    let mut launched_entry = agent_entry();
    launched_entry.root = root.clone();
    launched_entry.once_per_checkout = Some(true);
    launched_entry.cron = Some("* * * * *".to_owned());
    let first = TaskFire::new(
        "agent-once",
        LoadedTask::new(
            "agent-once",
            launched_entry.clone(),
            catalog::TaskSource::Instance,
        ),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    let (launched_fire_id, _) = first.core.open_fire(&mut |_, _, _| {}).unwrap();
    let mut published = crate::store::run::RunRecord::new(
        WorkspaceId::from_project_root(&root),
        crate::ids::AgentKind::new_unchecked("codex"),
        crate::agents::PermissionMode::Auto,
        "task".to_owned(),
        root.clone(),
    );
    published.loop_fire = Some(launched_fire_id.clone());
    crate::harness::run::create(&state, &published).unwrap();
    task_record_store::mutate(|records| {
        records
            .get_mut(&first.core.task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap()
            .opener = None;
    })
    .unwrap();
    assert_eq!(run_log::settle_open_fires(&root, &mut |_, _, _| {}), 1);
    let settled_launched = task_record::load()
        .unwrap()
        .get(&first.core.task_id)
        .unwrap()
        .marks
        .get(&root)
        .unwrap()
        .result;
    assert_eq!(settled_launched, Some(LoopRunResult::Launched));

    let mut second = TaskFire::new(
        "agent-once",
        LoadedTask::new("agent-once", launched_entry, catalog::TaskSource::Instance),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    let mut before_launch_calls = 0;
    let plan = second
        .prepare(
            &mut |_| {
                before_launch_calls += 1;
                Ok(())
            },
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        )
        .unwrap();
    assert!(matches!(plan, TaskFirePlan::AlreadyLaunched));
    assert_eq!(before_launch_calls, 0);

    let shell_entry = TaskEntry {
        root: root.clone(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        once_per_checkout: Some(true),
        cron: Some("* * * * *".to_owned()),
        ..TaskEntry::default()
    };
    let mut errored_first = TaskFire::new(
        "shell-once",
        LoadedTask::new(
            "shell-once",
            shell_entry.clone(),
            catalog::TaskSource::Config,
        ),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    let _ = errored_first.core.open_fire(&mut |_, _, _| {}).unwrap();
    task_record_store::mutate(|records| {
        records
            .get_mut(&errored_first.core.task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap()
            .opener = None;
    })
    .unwrap();
    errored_first.core.finished = true;
    assert_eq!(run_log::settle_open_fires(&root, &mut |_, _, _| {}), 1);
    let settled_errored = task_record::load()
        .unwrap()
        .get(&errored_first.core.task_id)
        .unwrap()
        .marks
        .get(&root)
        .unwrap()
        .result;
    assert_eq!(settled_errored, Some(LoopRunResult::Errored));

    let mut errored_next = TaskFire::new(
        "shell-once",
        LoadedTask::new("shell-once", shell_entry, catalog::TaskSource::Config),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    let mut started = 0;
    let plan = errored_next
        .prepare(
            &mut |_| Ok(()),
            &mut |_| {
                started += 1;
                Ok(crate::ids::WorkflowRunId::new())
            },
            &mut |_, _, _| {},
        )
        .unwrap();
    assert_eq!(started, 1);
    let TaskFirePlan::Done(done) = plan else {
        panic!("expected freed checkout to fire, got {plan:?}");
    };
    assert_eq!(done.record.result, LoopRunResult::Launched);
}

#[test]
fn dead_mark_with_live_workflow_run_backfills_run_and_holds_next_tick() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::runner::tests::dead_mark_with_live_workflow_run_backfills_run_and_holds_next_tick",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    record_room(&root).unwrap();
    let state = StatePaths::for_project_root(&root).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    runtime.ensure_dirs().unwrap();
    let entry = TaskEntry {
        root: root.clone(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        once_per_checkout: Some(true),
        cron: Some("* * * * *".to_owned()),
        ..TaskEntry::default()
    };
    super::super::instances::insert(&state, "live-wf", &entry).unwrap();
    let catalog = TaskCatalog::load(Some(&root)).unwrap();
    let mut first = TaskFire::new(
        "live-wf",
        LoadedTask::new("live-wf", entry.clone(), catalog::TaskSource::Instance),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    let (fire_id, _) = first.core.open_fire(&mut |_, _, _| {}).unwrap();
    first.core.finished = true;
    let run_id = crate::ids::WorkflowRunId::new();
    let mut run = crate::store::workflow_run::Record::sample(run_id.clone(), &root);
    run.starter = crate::store::workflow_run::Starter::Task {
        task: "live-wf".to_owned(),
        fire: fire_id,
        evidence: None,
        facts: serde_json::Value::Null,
        manual: false,
        booked_by: Vec::new(),
        booked_tier: None,
        on: None,
    };
    run.report = true;
    let run_paths = state.workflow_run(&run_id);
    std::fs::create_dir_all(&run_paths.home).unwrap();
    std::fs::write(&run_paths.record, serde_json::to_vec(&run).unwrap()).unwrap();
    task_record_store::mutate(|records| {
        let mark = records
            .get_mut(&first.core.task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap();
        mark.opener = None;
        mark.run = None;
    })
    .unwrap();

    assert_eq!(run_log::settle_open_fires(&root, &mut |_, _, _| {}), 0);
    let mark = task_record::load()
        .unwrap()
        .get(&first.core.task_id)
        .unwrap()
        .marks
        .get(&root)
        .unwrap()
        .clone();
    assert_eq!(
        mark.run.as_ref(),
        Some(&run_id),
        "settle must backfill the live workflow run onto the open mark"
    );
    assert_eq!(mark.result, None);

    let mut second = TaskFire::new(
        "live-wf",
        LoadedTask::new("live-wf", entry, catalog::TaskSource::Instance),
        &catalog,
        LoopRunMode::Scheduled,
        Timestamp::now(),
        Arc::new(MachineConfig::default()),
        None,
        Instant::now(),
    )
    .unwrap();
    let mut before_launch_calls = 0;
    let plan = second
        .prepare(
            &mut |_| {
                before_launch_calls += 1;
                Ok(())
            },
            &mut crate::launcher::workflow_start::start_task_command,
            &mut |_, _, _| {},
        )
        .unwrap();
    assert!(matches!(plan, TaskFirePlan::AlreadyLaunched));
    assert_eq!(before_launch_calls, 0);

    let prior = super::super::tests::zdt(2026, 6, 24, 8, 0, 0).timestamp();
    let next_minute = super::super::tests::zdt(2026, 6, 24, 8, 1, 0);
    let key = first.core.task_id.to_string();
    crate::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("loop-fire.json"),
        &std::collections::BTreeMap::from([(key.clone(), prior)]),
    )
    .unwrap();
    super::super::fire::fire_due_tasks(
        &runtime,
        Some(&root),
        &next_minute,
        super::super::fire::LoopRunHost::Detached,
        None,
    );
    let stamps = super::super::fire::last_stamps(&runtime);
    assert_eq!(
        stamps.get(&key).copied(),
        Some(prior),
        "planner must hold the scope after run backfill without advancing the stamp"
    );
}
