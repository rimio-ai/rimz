use super::*;

fn entry() -> TaskEntry {
    TaskEntry {
        root: "/repo".into(),
        dir: Some("/trees/followup/subdir".into()),
        ..TaskEntry::default()
    }
}

fn paths_for(task: &LoadedTask, arming: Option<&Arming>) -> Vec<PathBuf> {
    worktree_pins(
        "nightly",
        task,
        arming,
        &crate::config::WorktreeConfig::default(),
        Timestamp::UNIX_EPOCH,
    )
    .into_iter()
    .map(|pin| {
        assert_eq!(pin.name, "nightly");
        pin.path
    })
    .collect()
}

fn paths(entry: TaskEntry, source: TaskSource, arming: Option<&Arming>) -> Vec<PathBuf> {
    paths_for(&LoadedTask::new("nightly", entry, source), arming)
}

#[test]
fn plain_tasks_pin_root_and_run_directory_even_with_invalid_actions() {
    for source in [TaskSource::Config, TaskSource::Instance] {
        assert_eq!(
            paths(entry(), source, None),
            vec![
                PathBuf::from("/repo"),
                PathBuf::from("/trees/followup/subdir")
            ]
        );
    }
}

#[test]
fn fanout_tasks_pin_only_root() {
    let task = TaskEntry {
        each_worktree: true,
        ..entry()
    };
    assert_eq!(
        paths(task, TaskSource::Config, None),
        vec![PathBuf::from("/repo")]
    );
}

#[test]
fn paused_and_granted_enabled_project_tasks_pin_while_disabled_expired_and_held_do_not() {
    let paused = Arming {
        enabled: true,
        at: None,
        pause_until: Some(Timestamp::from_second(10).unwrap()),
        strikes: None,
    };
    let enabled = Arming {
        enabled: true,
        at: None,
        pause_until: None,
        strikes: None,
    };
    assert_eq!(paths(entry(), TaskSource::Config, Some(&paused)).len(), 2);
    for strikes in [None, Some(3)] {
        let disabled = Arming {
            enabled: false,
            strikes,
            ..paused
        };
        assert!(paths(entry(), TaskSource::Config, Some(&disabled)).is_empty());
        assert!(paths(entry(), TaskSource::Project, Some(&disabled)).is_empty());
    }
    assert!(paths(entry(), TaskSource::Project, None).is_empty());
    for arming in [&enabled, &paused] {
        let project_entry = TaskEntry {
            worktree: Some("feature-a".to_owned()),
            ..entry()
        };
        let pinned = paths(project_entry, TaskSource::Project, Some(arming));
        assert!(pinned.contains(&PathBuf::from("/repo")), "{pinned:?}");
        assert!(
            pinned.contains(&PathBuf::from("/trees/followup/subdir")),
            "{pinned:?}"
        );
        let expected_wt = crate::utils::path::normalize_path_lexical(
            &crate::worktree::worktree_path(
                Path::new("/repo"),
                &crate::config::WorktreeConfig::default(),
                "feature-a",
            )
            .unwrap(),
        );
        assert!(pinned.contains(&expected_wt), "{pinned:?}");

        let held_task = LoadedTask::new("nightly", entry(), TaskSource::Project).with_held(Some(
            crate::trust::HeldItemRefusal::direct(
                crate::trust::ItemId::new(crate::trust::ItemKind::Task, "nightly"),
                crate::trust::ItemState::New,
                None,
                Some(PathBuf::from("/repo")),
            ),
        ));
        assert!(paths_for(&held_task, Some(arming)).is_empty());
    }
    assert!(
        paths(
            TaskEntry {
                deadline: Some(Timestamp::UNIX_EPOCH),
                ..entry()
            },
            TaskSource::Instance,
            None
        )
        .is_empty()
    );
}

#[test]
fn strict_sources_read_all_rooms_and_allow_absent_instance_files() {
    let dir = tempfile::tempdir().unwrap();
    let config_root = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("empty")).unwrap();
    let room = dir.path().join("room");
    let file = instances::path(&room);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        serde_json::to_vec(&Tasks(BTreeMap::from([("nightly".into(), entry())]))).unwrap(),
    )
    .unwrap();
    let pins = pins_from_sources(
        dir.path(),
        config_root.path(),
        Tasks::default(),
        &BTreeMap::new(),
        &crate::config::WorktreeConfig::default(),
        Timestamp::UNIX_EPOCH,
    )
    .unwrap();
    assert_eq!(pins.len(), 2);
    let broken = instances::path(&dir.path().join("other-room"));
    std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
    std::fs::write(&broken, "not json").unwrap();
    let error = pins_from_sources(
        dir.path(),
        config_root.path(),
        Tasks::default(),
        &BTreeMap::new(),
        &crate::config::WorktreeConfig::default(),
        Timestamp::UNIX_EPOCH,
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains(&broken.display().to_string()));
}

#[test]
fn strict_sources_preserve_same_names_in_other_roots_and_machine_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let config_root = tempfile::tempdir().unwrap();
    let file = instances::path(&dir.path().join("room"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        serde_json::to_vec(&Tasks(BTreeMap::from([("nightly".into(), entry())]))).unwrap(),
    )
    .unwrap();
    let machine = Tasks(BTreeMap::from([(
        "nightly".into(),
        TaskEntry {
            dir: Some("/machine".into()),
            ..entry()
        },
    )]));
    let pins = pins_from_sources(
        dir.path(),
        config_root.path(),
        machine,
        &BTreeMap::new(),
        &crate::config::WorktreeConfig::default(),
        Timestamp::UNIX_EPOCH,
    )
    .unwrap();
    assert_eq!(
        pins.iter()
            .map(|pin| pin.path.as_path())
            .collect::<Vec<_>>(),
        [Path::new("/repo"), Path::new("/machine")]
    );
    let machine = Tasks(BTreeMap::from([(
        "nightly".into(),
        TaskEntry {
            root: "/other".into(),
            dir: None,
            ..entry()
        },
    )]));
    let pins = pins_from_sources(
        dir.path(),
        config_root.path(),
        machine,
        &BTreeMap::new(),
        &crate::config::WorktreeConfig::default(),
        Timestamp::UNIX_EPOCH,
    )
    .unwrap();
    assert_eq!(pins.len(), 3);
    assert!(
        pins.iter()
            .any(|pin| pin.path == Path::new("/trees/followup/subdir"))
    );
}

#[test]
fn strict_sources_pin_granted_enabled_repo_task_worktrees_and_skip_held_or_disabled() {
    let workspaces = tempfile::tempdir().unwrap();
    let config_root = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let rimz_dir = project.path().join(".rimz");
    std::fs::create_dir_all(&rimz_dir).unwrap();
    std::fs::write(
        rimz_dir.join("config.toml"),
        "[tasks.granted-enabled]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\nworktree = 'wt-pinned'\n\
         [tasks.granted-disabled]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\nworktree = 'wt-off'\n\
         [tasks.held-enabled]\nargs = ['true']\ntimeout = '1m'\ncron = '0 * * * *'\nworktree = 'wt-held'\n",
    )
    .unwrap();
    crate::trust::grant_item_with_roots(
        project.path(),
        config_root.path(),
        &crate::trust::ItemId::new(crate::trust::ItemKind::Task, "granted-enabled"),
    )
    .unwrap();
    crate::trust::grant_item_with_roots(
        project.path(),
        config_root.path(),
        &crate::trust::ItemId::new(crate::trust::ItemKind::Task, "granted-disabled"),
    )
    .unwrap();

    let arming = BTreeMap::from([
        (
            Binding::for_task("granted-enabled", TaskSource::Project, project.path()).key(),
            Arming {
                enabled: true,
                at: None,
                pause_until: None,
                strikes: None,
            },
        ),
        (
            Binding::for_task("held-enabled", TaskSource::Project, project.path()).key(),
            Arming {
                enabled: true,
                at: None,
                pause_until: None,
                strikes: None,
            },
        ),
    ]);
    let worktree_cfg = crate::config::WorktreeConfig::default();
    let pins = pins_from_sources(
        workspaces.path(),
        config_root.path(),
        Tasks::default(),
        &arming,
        &worktree_cfg,
        Timestamp::UNIX_EPOCH,
    )
    .unwrap();
    let expected_wt = crate::utils::path::normalize_path_lexical(
        &crate::worktree::worktree_path(project.path(), &worktree_cfg, "wt-pinned").unwrap(),
    );
    assert_eq!(
        pins.iter().map(|pin| pin.name.as_str()).collect::<Vec<_>>(),
        vec!["granted-enabled", "granted-enabled"],
        "{pins:?}"
    );
    assert!(pins.iter().any(|pin| pin.path == project.path()));
    assert!(pins.iter().any(|pin| pin.path == expected_wt));
}

#[test]
fn strict_sources_reject_unreadable_workspace_listing() {
    let dir = tempfile::tempdir().unwrap();
    let config_root = tempfile::tempdir().unwrap();
    let file = dir.path().join("workspaces");
    std::fs::write(&file, "not a directory").unwrap();
    let error = pins_from_sources(
        &file,
        config_root.path(),
        Tasks::default(),
        &BTreeMap::new(),
        &crate::config::WorktreeConfig::default(),
        Timestamp::UNIX_EPOCH,
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains(&file.display().to_string()));
}
