use super::*;

#[test]
fn room_reaping_preserves_other_rooms() {
    let dir = tempfile::tempdir().unwrap();
    let root_a = dir.path().join("a");
    let root_b = dir.path().join("b");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();
    let paths_a = StatePaths::for_project_root(&root_a).unwrap();
    let paths_b = StatePaths::for_project_root(&root_b).unwrap();
    for (root, paths) in [(&root_a, &paths_a), (&root_b, &paths_b)] {
        let workspace = crate::workspace::WorkspaceResolver::resolve(root, None).unwrap();
        crate::workspace::record::write(
            paths,
            &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
        )
        .unwrap();
        instances::insert(
            paths,
            "actionless",
            &TaskEntry {
                root: root.clone(),
                when: Some(vec!["ci=failed".into()]),
                ..TaskEntry::default()
            },
        )
        .unwrap();
    }
    let before_b = std::fs::read(instances::path(&paths_b.root)).unwrap();
    assert_eq!(TaskCatalog::reap_dead_deliveries_for(&root_a).unwrap(), 1);
    assert!(instances::load_from(&paths_a.root).0.is_empty());
    assert_eq!(
        std::fs::read(instances::path(&paths_b.root)).unwrap(),
        before_b
    );
    assert_eq!(TaskCatalog::reap_dead_deliveries_for(&root_a).unwrap(), 0);
}

#[test]
fn removing_a_task_keeping_runs_leaves_its_unacted_run_live_and_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("room");
    std::fs::create_dir_all(&root).unwrap();
    let paths = StatePaths::for_project_root(&root).unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&root, None).unwrap();
    crate::workspace::record::write(
        &paths,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();
    instances::insert(
        &paths,
        "review",
        &TaskEntry {
            root: root.clone(),
            ..task("review")
        },
    )
    .unwrap();
    let catalog = TaskCatalog::load_room(&root).unwrap();
    let binding = catalog.visible["review"].binding("review");
    mint(&binding, None).unwrap();
    let id = super::super::task_record::load()
        .unwrap()
        .live(&binding.key())
        .map(|(id, _)| id.clone())
        .unwrap();
    let record =
        crate::store::workflow_run::Record::sample(crate::ids::WorkflowRunId::new(), &root)
            .task_started("review", crate::ids::FireId::new(&id));
    let run_paths = paths.workflow_run(&record.id);
    std::fs::create_dir_all(&run_paths.home).unwrap();
    std::fs::write(&run_paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(
        task_runs(&paths, &id).unwrap(),
        vec![(record.id.clone(), false)],
        "the fixture run is unacted"
    );

    // A booking that no longer is the one the caller was checked against stays.
    let other = crate::agents::LaunchedBy {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        agent_id: "launch-other".into(),
    };
    let (mutation, alive) = catalog
        .remove_keeping_runs("review", &[other], std::iter::empty())
        .unwrap();
    assert!(!mutation.changed);
    assert!(alive.is_empty());
    assert!(instances::load_from(&paths.root).0.contains_key("review"));

    let (mutation, alive) = catalog
        .remove_keeping_runs("review", &[], std::iter::empty())
        .unwrap();

    assert!(mutation.changed);
    let alive = alive
        .iter()
        .map(|alive| match &alive.launch {
            super::super::launches::Launch::Workflow(run) => run.id.clone(),
            other => panic!("unexpected launch {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(alive, vec![record.id.clone()]);
    let after = crate::store::workflow_run::load(&run_paths)
        .unwrap()
        .unwrap();
    assert_eq!(after.ended, None);
    assert_eq!(
        after.starter,
        crate::store::workflow_run::Starter::Hand,
        "the run is released from the task"
    );
    assert!(instances::load_from(&paths.root).0.is_empty());
}

fn task(label: &str) -> TaskEntry {
    TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        label: Some(label.to_owned()),
        root: PathBuf::from("/repo"),
        cron: Some("0 * * * *".to_owned()),
        ..TaskEntry::default()
    }
}

#[test]
fn pending_deliveries_filter_scope_and_sort_one_shot_triggers() {
    use super::super::pending::{pending_waits_by_session, session_deliveries};
    use crate::config::TaskTarget;
    use crate::ids::{AgentKind, AgentSessionId};

    let target = TaskTarget {
        kind: AgentKind::new_unchecked("claude"),
        session: AgentSessionId::from("session"),
        handle: "coder".into(),
    };
    let command = TaskEntry {
        root: PathBuf::from("/repo"),
        wait: Some(target.clone()),
        watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
        ..TaskEntry::default()
    };
    let signal = TaskEntry {
        watch: None,
        signal: Some("pr.merged".into()),
        ..command.clone()
    };
    let timer = TaskEntry {
        watch: None,
        fire_at: Some("2026-06-01T12:00:00Z".parse().unwrap()),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at: "2026-06-01T10:00:00Z".parse().unwrap(),
            delay: None,
            reader: None,
            joined_until: None,
        }),
        ..command.clone()
    };
    let catalog = TaskCatalog::from_layers(
        Tasks(BTreeMap::from([
            ("z-command".into(), command.clone()),
            ("a-command".into(), command.clone()),
            (
                "m-make".into(),
                TaskEntry {
                    watch: Some(crate::config::WatchSpec::Command("make".to_owned())),
                    ..command.clone()
                },
            ),
            ("a-later-timer".into(), timer.clone()),
            (
                "z-sooner-timer".into(),
                TaskEntry {
                    fire_at: Some("2026-06-01T11:00:00Z".parse().unwrap()),
                    ..timer
                },
            ),
            ("signal".into(), signal.clone()),
            (
                "standing".into(),
                TaskEntry {
                    repeat: true,
                    ..signal
                },
            ),
            (
                "other-root".into(),
                TaskEntry {
                    root: PathBuf::from("/elsewhere"),
                    ..command.clone()
                },
            ),
            (
                "other-session".into(),
                TaskEntry {
                    wait: Some(TaskTarget {
                        session: AgentSessionId::from("other"),
                        ..target.clone()
                    }),
                    ..command.clone()
                },
            ),
            (
                "no-delivery".into(),
                TaskEntry {
                    wait: None,
                    args: vec!["true".to_owned()],
                    timeout: Some("1m".to_owned()),
                    ..command.clone()
                },
            ),
        ])),
        Tasks(BTreeMap::from([("machine".into(), command)])),
        None,
        Some(Path::new("/repo")),
    );
    let agent = crate::testkit::agent_state(
        target.kind.as_str(),
        target.session.as_str(),
        jiff::Timestamp::UNIX_EPOCH,
    );
    let session = (target.kind, target.session);
    assert_eq!(
        session_deliveries(&catalog, Path::new("/repo"), Some(&agent), &[])
            .map(|(name, _)| name)
            .collect::<Vec<_>>(),
        vec![
            "a-command",
            "a-later-timer",
            "m-make",
            "signal",
            "standing",
            "z-command",
            "z-sooner-timer"
        ]
    );
    let waits = pending_waits_by_session(&catalog, Path::new("/repo"));
    assert_eq!(
        waits[&session]
            .iter()
            .map(|wait| wait.name.as_str())
            .collect::<Vec<_>>(),
        vec![
            "z-sooner-timer",
            "a-later-timer",
            "a-command",
            "m-make",
            "z-command",
            "signal"
        ]
    );
    assert_eq!(waits.len(), 2);
}

#[test]
fn foreign_machine_preserves_instance_and_both_bindings() {
    let instance = task("instance");
    let mut machine = task("machine");
    machine.root = PathBuf::from("/other");
    let catalog = TaskCatalog::from_layers(
        Tasks(BTreeMap::from([("same".to_owned(), instance.clone())])),
        Tasks(BTreeMap::from([("same".to_owned(), machine.clone())])),
        None,
        Some(Path::new("/repo")),
    );

    let loaded = &catalog.visible()["same"];
    assert_eq!(loaded.source(), TaskSource::Instance);
    assert_eq!(loaded.entry(), &instance);
    for (source, entry) in [
        (TaskSource::Instance, instance),
        (TaskSource::Config, machine),
    ] {
        assert!(catalog.row_bindings.contains(&Binding::for_task(
            "same",
            source,
            &entry.resolved_root(),
        )));
    }
}

#[test]
fn skipped_machine_rows_keep_their_bindings_for_gc() {
    let skipped = Tasks(BTreeMap::from([
        ("bare".to_owned(), TaskEntry::default()),
        (
            "relative".to_owned(),
            TaskEntry {
                root: PathBuf::from("nowhere/x"),
                ..TaskEntry::default()
            },
        ),
    ]));
    let catalog = TaskCatalog::from_layers(
        Tasks::default(),
        Tasks::default(),
        None,
        Some(Path::new("/repo")),
    )
    .with_skipped_machine(skipped);

    for name in ["bare", "relative"] {
        assert!(
            catalog.row_bindings.contains(&Binding::for_task(
                name,
                TaskSource::Config,
                Path::new("/repo"),
            )),
            "{name}: gc would prune the record it keeps once its root is fixed"
        );
    }
}

#[test]
fn held_project_task_shadows_machine_for_new_fires_while_named_rows_keep_shadowed() {
    let refusal = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Task, "same"),
        crate::trust::ItemState::New,
        None,
        Some(PathBuf::from("/repo")),
    );
    let blocked_refusal = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Task, "blocked"),
        crate::trust::ItemState::New,
        None,
        Some(PathBuf::from("/repo")),
    );
    let catalog = TaskCatalog::from_layers(
        Tasks(BTreeMap::from([("same".to_owned(), task("instance"))])),
        Tasks(BTreeMap::from([("same".to_owned(), task("machine"))])),
        Some(ProjectTasks {
            tasks: Tasks(BTreeMap::from([
                ("same".to_owned(), task("project")),
                ("blocked".to_owned(), task("blocked")),
            ])),
            held: BTreeMap::from([
                ("same".to_owned(), refusal.clone()),
                ("blocked".to_owned(), blocked_refusal.clone()),
            ]),
            config_path: PathBuf::from("/repo/.rimz/config.toml"),
            source_unavailable: false,
        }),
        Some(Path::new("/repo")),
    );

    assert_eq!(
        catalog.visible()["same"].entry.label.as_deref(),
        Some("project")
    );
    assert_eq!(catalog.visible()["same"].held(), Some(&refusal));
    assert_eq!(
        catalog
            .for_binding(&Binding::for_task(
                "same",
                TaskSource::Config,
                Path::new("/repo")
            ))
            .unwrap()
            .entry
            .label
            .as_deref(),
        Some("machine")
    );
    assert_eq!(catalog.visible()["blocked"].source, TaskSource::Project);
    assert_eq!(catalog.visible()["blocked"].held(), Some(&blocked_refusal));
}

#[test]
fn shadowed_watch_tasks_surfaces_only_shadowed_instance_watches() {
    let mut watch_instance = task("instance-watch");
    watch_instance.cron = None;
    watch_instance.watch = Some(crate::config::WatchSpec::Command("true".to_owned()));
    let refusal = crate::trust::HeldItemRefusal::direct(
        crate::trust::ItemId::new(crate::trust::ItemKind::Task, "build"),
        crate::trust::ItemState::New,
        None,
        Some(PathBuf::from("/repo")),
    );
    let catalog = TaskCatalog::from_layers(
        Tasks(BTreeMap::from([
            ("build".to_owned(), watch_instance),
            ("plain".to_owned(), task("instance-plain")),
        ])),
        Tasks::default(),
        Some(ProjectTasks {
            tasks: Tasks(BTreeMap::from([
                ("build".to_owned(), task("project-build")),
                ("plain".to_owned(), task("project-plain")),
            ])),
            held: BTreeMap::from([("build".to_owned(), refusal)]),
            config_path: PathBuf::from("/repo/.rimz/config.toml"),
            source_unavailable: false,
        }),
        Some(Path::new("/repo")),
    );

    let shadowed: Vec<_> = catalog
        .shadowed_watch_tasks()
        .map(|(name, row)| (name.to_owned(), row.source(), row.entry.label.clone()))
        .collect();
    assert_eq!(
        shadowed,
        vec![(
            "build".to_owned(),
            TaskSource::Instance,
            Some("instance-watch".to_owned()),
        )]
    );
}

#[test]
fn trusted_project_wins_both_merges() {
    let catalog = TaskCatalog::from_layers(
        Tasks(BTreeMap::from([("same".to_owned(), task("instance"))])),
        Tasks(BTreeMap::from([("same".to_owned(), task("machine"))])),
        Some(ProjectTasks {
            tasks: Tasks(BTreeMap::from([("same".to_owned(), task("project"))])),
            held: BTreeMap::new(),
            config_path: PathBuf::from("/repo/.rimz/config.toml"),
            source_unavailable: false,
        }),
        Some(Path::new("/repo")),
    );

    assert_eq!(
        catalog.visible()["same"].entry.label.as_deref(),
        Some("project")
    );
    assert!(
        catalog
            .row_bindings
            .iter()
            .any(|binding| binding.key() == "machine::same")
    );
    assert!(catalog.row_bindings.contains(&Binding::for_task(
        "same",
        TaskSource::Project,
        Path::new("/repo"),
    )));
}

#[test]
fn empty_project_layer_keeps_its_project_root() {
    let catalog = TaskCatalog::from_layers(
        Tasks::default(),
        Tasks::default(),
        Some(ProjectTasks {
            tasks: Tasks::default(),
            held: BTreeMap::new(),
            config_path: PathBuf::from("/repo/.rimz/config.toml"),
            source_unavailable: false,
        }),
        Some(Path::new("/repo")),
    );

    assert_eq!(catalog.project_root.as_deref(), Some(Path::new("/repo")));
}

#[test]
fn malformed_schedule_stays_visible_with_valid_action() {
    let mut entry = task("still runnable manually");
    entry.fire_at = Some(jiff::Timestamp::UNIX_EPOCH);
    let catalog = TaskCatalog::from_layers(
        Tasks::default(),
        Tasks(BTreeMap::from([("broken".to_owned(), entry)])),
        None,
        None,
    );
    let loaded = &catalog.visible()["broken"];

    assert!(matches!(loaded.action(), Ok(TaskAction::Shell(_))));
    assert!(matches!(
        loaded.trigger(),
        Err(ScheduleErr::TimeConflict { .. })
    ));
}

#[test]
fn ephemeral_tasks_are_one_shot_or_deadline_bound() {
    let mut entry = task("wait");
    assert!(!super::super::TaskShape::compile("task", &entry).is_ephemeral());

    entry.cron = None;
    assert!(super::super::TaskShape::compile("task", &entry).is_ephemeral());

    entry.cron = Some("*/15 * * * *".to_owned());
    entry.deadline = Some(jiff::Timestamp::UNIX_EPOCH);
    assert!(super::super::TaskShape::compile("task", &entry).is_ephemeral());

    entry.cron = None;
    entry.signal = Some("ci.failed".to_owned());
    entry.wait_meta = Some(crate::config::WaitMeta {
        armed_at: jiff::Timestamp::UNIX_EPOCH,
        delay: None,
        reader: None,
        joined_until: None,
    });
    assert!(super::super::TaskShape::compile("task", &entry).is_ephemeral());
    assert_eq!(TaskSource::from_entry(&entry), TaskSource::Instance);

    entry.signal = None;
    entry.deadline = None;
    entry.when = Some(vec!["team.stage=Done".to_owned()]);
    assert!(super::super::TaskShape::compile("task", &entry).is_ephemeral());
    entry.repeat = true;
    assert!(!super::super::TaskShape::compile("task", &entry).is_ephemeral());
}

#[test]
fn when_and_signal_rows_fire_once_unless_repeat_and_clocks_always_repeat() {
    let base = TaskEntry {
        cron: None,
        ..task("row")
    };
    let rows = [
        (
            "every",
            TaskEntry {
                cron: Some("0 * * * *".into()),
                ..base.clone()
            },
            false,
        ),
        (
            "cron",
            TaskEntry {
                cron: Some("0 * * * *".into()),
                ..base.clone()
            },
            false,
        ),
        (
            "signal",
            TaskEntry {
                signal: Some("ci.failed".into()),
                ..base.clone()
            },
            true,
        ),
        (
            "when",
            TaskEntry {
                when: Some(vec!["pr=open".into()]),
                ..base.clone()
            },
            true,
        ),
    ];
    for (trigger, entry, spent) in rows {
        let once = super::super::TaskShape::compile("row", &entry).is_ephemeral();
        assert_eq!(once, spent, "{trigger} without repeat");
        let repeating = TaskEntry {
            repeat: true,
            ..entry
        };
        assert!(
            !super::super::TaskShape::compile("row", &repeating).is_ephemeral(),
            "{trigger} with repeat"
        );
    }
}

#[test]
fn a_team_binding_is_standing_without_repeat() {
    let entry: TaskEntry = serde_json::from_value(serde_json::json!({
        "wait": {"kind": "claude", "session": "s", "handle": "@coder"},
        "team": "forge#feature",
        "signal": "ci.failed",
        "match": {"path": "/r/feature"},
        "root": "/r",
        "dir": "/r/feature",
    }))
    .unwrap();
    let shape = super::super::TaskShape::compile("binding", &entry);
    assert!(!shape.is_ephemeral());
    assert!(!shape.trigger().as_ref().unwrap().once);
}

#[test]
fn vanished_delivery_root_is_not_alive() {
    let dir = tempfile::tempdir().expect("tempdir");
    let entry = TaskEntry {
        root: dir.path().join("vanished"),
        ..TaskEntry::default()
    };
    let target = crate::config::TaskTarget {
        kind: crate::ids::AgentKind::new_unchecked("claude"),
        session: "missing-session".into(),
        handle: "@claude".to_owned(),
    };

    assert!(
        delivery_holder(&entry.resolved_root(), &target)
            .expect("check vanished target")
            .is_none()
    );
}

#[test]
fn prune_records_drops_gone_checkout_latches_and_keeps_live_and_task_scoped_latches() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::catalog::tests::prune_records_drops_gone_checkout_latches_and_keeps_live_and_task_scoped_latches",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let live_wt = dir.path().join("wt-live");
    let gone_wt = dir.path().join("wt-gone");
    let blocker_file = dir.path().join("not-a-dir");
    let non_not_found_wt = blocker_file.join("wt-unreadable");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&live_wt).unwrap();
    std::fs::write(&blocker_file, b"").unwrap();
    let entry = TaskEntry {
        root: root.clone(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["team.stage=Done".to_owned()]),
        repeat: true,
        each_worktree: true,
        ..TaskEntry::default()
    };
    let catalog = TaskCatalog::from_layers(
        Tasks::default(),
        Tasks(BTreeMap::from([("fanout".to_owned(), entry)])),
        None,
        Some(&root),
    );
    let binding = Binding::for_task("fanout", TaskSource::Config, &root);
    let latch = super::super::task_record::ConditionLatch {
        when: "team.stage=Done".to_owned(),
        hold: None,
        run_dir: root.clone(),
    };
    let id = super::super::task_record_store::mutate(|records| {
        let (id, record) = records.bind(&binding);
        record
            .condition_latches
            .insert(String::new(), latch.clone());
        record
            .condition_latches
            .insert(live_wt.display().to_string(), latch.clone());
        record
            .condition_latches
            .insert(gone_wt.display().to_string(), latch.clone());
        record
            .condition_latches
            .insert(non_not_found_wt.display().to_string(), latch.clone());
        id
    })
    .unwrap();

    assert_eq!(catalog.prune_records().unwrap(), 1);
    let after = super::super::task_record::load().unwrap();
    let latches = &after.get(&id).expect("live record kept").condition_latches;
    let mut expected = vec![
        String::new(),
        live_wt.display().to_string(),
        non_not_found_wt.display().to_string(),
    ];
    expected.sort();
    assert_eq!(
        latches.keys().cloned().collect::<Vec<_>>(),
        expected,
        "only NotFound checkout latch dropped; empty key, live checkout, and non-NotFound checkout kept: {latches:?}"
    );
}

#[test]
fn prune_records_keeps_workspace_records_when_project_source_unavailable() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::catalog::tests::prune_records_keeps_workspace_records_when_project_source_unavailable",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let ws_binding = Binding::for_task("nightly", TaskSource::Project, &root);
    let dead_machine_binding = Binding::for_task("gone-machine", TaskSource::Config, &root);
    let (ws_id, machine_id) = super::super::task_record_store::mutate(|records| {
        let (ws_id, ws_record) = records.bind(&ws_binding);
        ws_record.arming = Some(Arming {
            enabled: true,
            at: None,
            pause_until: None,
            strikes: None,
        });
        let (machine_id, machine_record) = records.bind(&dead_machine_binding);
        machine_record.arming = Some(Arming {
            enabled: true,
            at: None,
            pause_until: None,
            strikes: None,
        });
        (ws_id, machine_id)
    })
    .unwrap();

    let catalog = TaskCatalog::from_layers(
        Tasks::default(),
        Tasks::default(),
        Some(ProjectTasks {
            tasks: Tasks::default(),
            held: BTreeMap::new(),
            config_path: root.join(".rimz/config.toml"),
            source_unavailable: true,
        }),
        Some(&root),
    );
    catalog.prune_records().unwrap();

    let after = super::super::task_record::load().unwrap();
    assert!(
        after.get(&ws_id).is_some_and(
            |record| record.is_live() && record.arming.as_ref().is_some_and(|a| a.enabled)
        ),
        "workspace arming record must stay live when project task source is unavailable"
    );
    assert!(
        after.get(&machine_id).is_none(),
        "dead machine record must still be pruned when only project tasks are unavailable"
    );
}
