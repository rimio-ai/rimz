use super::*;
use crate::fs_watch;
use std::path::PathBuf;

struct NoopWatcher;

impl notify::Watcher for NoopWatcher {
    fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
        Ok(Self)
    }
    fn watch(&mut self, _: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
        Ok(())
    }
    fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
        Ok(())
    }
    fn kind() -> notify::WatcherKind {
        notify::WatcherKind::PollWatcher
    }
}

fn config(
    kind: crate::config::LspServerKind,
    extensions: &[&str],
    root_markers: &[&str],
) -> crate::config::LspServerConfig {
    let mut config: crate::config::LspServerConfig = serde_json::from_value(json!({
        "command": ["stub"],
        "extensions": extensions,
        "root-markers": root_markers,
    }))
    .unwrap();
    config.kind = Some(kind);
    config
}

#[test]
fn python_arms_watch_configuration_basenames() {
    for kind in [
        crate::config::LspServerKind::Ty,
        crate::config::LspServerKind::Ruff,
        crate::config::LspServerKind::Pyright,
        crate::config::LspServerKind::Basedpyright,
        crate::config::LspServerKind::RustAnalyzer,
    ] {
        let output = changes(
            &mut NoopWatcher,
            Path::new("/checkout"),
            &config(kind, &["py"], &["Cargo.toml"]),
            vec![Ok(Event::new(EventKind::Modify(ModifyKind::Any))
                .add_path("/checkout/pyproject.toml".into()))],
            &|_, _| {},
        );
        assert_eq!(
            output.map_or(0, |output| output["changes"].as_array().unwrap().len()),
            usize::from(kind != crate::config::LspServerKind::RustAnalyzer),
            "{kind:?}"
        );
        for (basename, expected) in [
            ("ty.toml", kind == crate::config::LspServerKind::Ty),
            ("ruff.toml", kind == crate::config::LspServerKind::Ruff),
        ] {
            let output = changes(
                &mut NoopWatcher,
                Path::new("/checkout"),
                &config(kind, &["py"], &[]),
                vec![Ok(Event::new(EventKind::Modify(ModifyKind::Any))
                    .add_path(Path::new("/checkout").join(basename)))],
                &|_, _| {},
            );
            assert_eq!(
                output.map_or(0, |output| output["changes"].as_array().unwrap().len()),
                usize::from(expected),
                "{kind}: {basename}"
            );
        }
    }
}

#[test]
fn python_cache_directories_are_excluded() {
    for path in [
        ".venv/lib/x.py",
        "venv/x.py",
        "__pycache__/x.pyc",
        ".tox/x.py",
        ".nox/x.py",
        ".mypy_cache/x.py",
        ".pytest_cache/x.py",
        ".ruff_cache/x.py",
    ] {
        assert!(excluded(Path::new(path)), "{path}");
    }
    assert!(!excluded(Path::new("src/x.py")));
}

#[test]
fn unwatchable_directories_are_reported_without_stopping() {
    struct RefusingWatcher(Option<i32>);
    impl notify::Watcher for RefusingWatcher {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            Ok(Self(None))
        }
        fn watch(&mut self, _: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
            Err(notify::Error::new(
                self.0.map_or(notify::ErrorKind::MaxFilesWatch, |code| {
                    notify::ErrorKind::Io(std::io::Error::from_raw_os_error(code))
                }),
            ))
        }
        fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
            Ok(())
        }
        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::PollWatcher
        }
    }
    let root = tempfile::tempdir().unwrap();
    for code in [None, Some(nix::libc::EACCES), Some(nix::libc::ENOSPC)] {
        let reports = std::cell::RefCell::new(Vec::new());
        register(&mut RefusingWatcher(code), root.path(), &|path, error| {
            reports
                .borrow_mut()
                .push((path.to_owned(), error.to_owned()));
        });
        let reports = reports.into_inner();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].0, root.path());
        assert!(!reports[0].1.is_empty());
    }
}

#[test]
fn excluded_directories_are_unwatched_and_new_directories_forward_saves() {
    let root = tempfile::tempdir().unwrap();
    for name in ["target", ".git", "node_modules"] {
        std::fs::create_dir(root.path().join(name)).unwrap();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher = fs_watch::recommended_watcher(move |event: notify::Result<Event>| {
        if event
            .as_ref()
            .is_ok_and(|event| !matches!(event.kind, EventKind::Access(_)))
        {
            let _ = tx.send(event);
        }
    })
    .unwrap();
    register(&mut watcher, root.path(), &|_, _| {});
    for name in ["target", ".git", "node_modules"] {
        std::fs::write(root.path().join(name).join("hidden.rs"), "").unwrap();
    }
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(200))
            .is_err()
    );
    let directory = root.path().join("new");
    std::fs::create_dir(&directory).unwrap();
    let config = config(crate::config::LspServerKind::RustAnalyzer, &["rs"], &[]);
    let event = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    changes(&mut watcher, root.path(), &config, vec![event], &|_, _| {});
    std::fs::write(directory.join("saved.rs"), "fn saved() {}").unwrap();
    let event = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    let output = changes(&mut watcher, root.path(), &config, vec![event], &|_, _| {}).unwrap();
    assert!(
        output["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["uri"].as_str().unwrap().ends_with("/new/saved.rs"))
    );
}

#[test]
fn watch_batch_filters_outputs_and_preserves_event_types() {
    let events = [
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path("/checkout/Cargo.toml".into()),
        Event::new(EventKind::Remove(notify::event::RemoveKind::Folder))
            .add_path("/checkout/old".into()),
        Event::new(EventKind::Create(notify::event::CreateKind::File))
            .add_path("/checkout/new.rs".into()),
        Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Any,
        )))
        .add_path("/checkout/lib.rs".into()),
        Event::new(EventKind::Remove(notify::event::RemoveKind::File))
            .add_path("/checkout/old.rs".into()),
        Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path("/checkout/a.rs".into())
            .add_path("/checkout/b.rs".into()),
        Event::new(EventKind::Create(notify::event::CreateKind::File))
            .add_path("/checkout/target/generated.rs".into())
            .add_path("/checkout/readme.md".into())
            .add_path("/elsewhere/lib.rs".into()),
    ];
    assert_eq!(
        changes(
            &mut NoopWatcher,
            Path::new("/checkout"),
            &config(
                crate::config::LspServerKind::RustAnalyzer,
                &["rs"],
                &["Cargo.toml"],
            ),
            events.into_iter().map(Ok).collect(),
            &|_, _| {},
        ),
        Some(json!({"changes": [
            {"uri": "file:///checkout/Cargo.toml", "type": 2},
            {"uri": "file:///checkout/old", "type": 3},
            {"uri": "file:///checkout/new.rs", "type": 1}, {"uri": "file:///checkout/lib.rs", "type": 2}, {"uri": "file:///checkout/old.rs", "type": 3}, {"uri": "file:///checkout/a.rs", "type": 3}, {"uri": "file:///checkout/b.rs", "type": 1}
        ]}))
    );
}

#[test]
fn new_directory_scan_forwards_files_saved_before_watch_registration() {
    let root = tempfile::tempdir().unwrap();
    let new_dir = root.path().join("new");
    let nested = new_dir.join("nested");
    let ignored = new_dir.join("target");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::create_dir_all(&ignored).unwrap();
    let early = nested.join("early.rs");
    std::fs::write(&early, "fn early() {}").unwrap();
    std::fs::write(ignored.join("ignored.rs"), "fn ignored() {}").unwrap();

    let output = changes(
        &mut NoopWatcher,
        root.path(),
        &config(crate::config::LspServerKind::RustAnalyzer, &["rs"], &[]),
        vec![Ok(Event::new(EventKind::Create(
            notify::event::CreateKind::Folder,
        ))
        .add_path(new_dir))],
        &|_, _| {},
    )
    .expect("backfill scan must forward pre-existing files in new directory");
    let early_uri = url::Url::from_file_path(&early).unwrap();
    assert_eq!(
        output,
        json!({"changes": [{"uri": early_uri.as_str(), "type": 1}]})
    );
}

#[test]
fn nested_root_markers_match_checkout_relative_path_not_basename() {
    let output = changes(
        &mut NoopWatcher,
        Path::new("/checkout"),
        &config(
            crate::config::LspServerKind::RustAnalyzer,
            &["rs"],
            &["sub/Cargo.toml"],
        ),
        vec![
            Ok(Event::new(EventKind::Modify(ModifyKind::Any))
                .add_path("/checkout/sub/Cargo.toml".into())),
            Ok(Event::new(EventKind::Modify(ModifyKind::Any))
                .add_path("/checkout/other/Cargo.toml".into())),
        ],
        &|_, _| {},
    );
    assert_eq!(
        output,
        Some(json!({"changes": [{"uri": "file:///checkout/sub/Cargo.toml", "type": 2}]}))
    );
}

#[test]
fn register_created_watches_subdirectories_created_during_scan() {
    struct RacingWatcher {
        trigger: std::path::PathBuf,
        raced_sub: std::path::PathBuf,
        watched: Vec<std::path::PathBuf>,
    }

    impl notify::Watcher for RacingWatcher {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            unreachable!()
        }
        fn watch(&mut self, path: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
            self.watched.push(path.to_path_buf());
            if path == self.trigger {
                let deep = self.raced_sub.join("deep");
                std::fs::create_dir_all(&deep).unwrap();
                std::fs::write(deep.join("late.rs"), "fn late() {}").unwrap();
            }
            Ok(())
        }
        fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
            Ok(())
        }
        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::PollWatcher
        }
    }

    let root = tempfile::tempdir().unwrap();
    let new_dir = root.path().join("new");
    let trigger_dir = root.path().join("trigger");
    let raced_sub = new_dir.join("raced_sub");
    let deep = raced_sub.join("deep");
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::create_dir_all(&trigger_dir).unwrap();

    let mut watcher = RacingWatcher {
        trigger: trigger_dir.clone(),
        raced_sub: raced_sub.clone(),
        watched: Vec::new(),
    };
    let output = changes(
        &mut watcher,
        root.path(),
        &config(crate::config::LspServerKind::RustAnalyzer, &["rs"], &[]),
        vec![
            Ok(Event::new(EventKind::Create(notify::event::CreateKind::Folder)).add_path(new_dir)),
            Ok(
                Event::new(EventKind::Create(notify::event::CreateKind::Folder))
                    .add_path(trigger_dir),
            ),
        ],
        &|_, _| {},
    )
    .expect("backfill scan must forward late.rs");
    let late_uri = url::Url::from_file_path(deep.join("late.rs")).unwrap();
    assert_eq!(
        output,
        json!({"changes": [{"uri": late_uri.as_str(), "type": 1}]})
    );
    assert!(
        watcher.watched.contains(&raced_sub),
        "raced_sub created during scan must be watched: {:?}",
        watcher.watched
    );
    assert!(
        watcher.watched.contains(&deep),
        "nested subdir created during scan must be watched: {:?}",
        watcher.watched
    );
}

#[test]
fn non_not_found_filesystem_errors_degrade_without_failing() {
    struct ReplacingWatcher {
        target: PathBuf,
    }

    impl notify::Watcher for ReplacingWatcher {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            unreachable!()
        }
        fn watch(&mut self, path: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
            if path == self.target {
                std::fs::remove_dir(&self.target).unwrap();
                std::fs::write(&self.target, "now a file").unwrap();
            }
            Ok(())
        }
        fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
            Ok(())
        }
        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::PollWatcher
        }
    }

    let root = tempfile::tempdir().unwrap();
    let file_path = root.path().join("plain.rs");
    std::fs::write(&file_path, "fn f() {}").unwrap();
    let reports = std::cell::RefCell::new(Vec::new());
    register(&mut NoopWatcher, &file_path, &|path, err| {
        reports
            .borrow_mut()
            .push((path.to_path_buf(), err.to_owned()));
    });
    assert!(
        reports.borrow().is_empty(),
        "NotADirectory on vanished dir must be ignored silently: {:?}",
        reports.borrow()
    );

    let replaced = root.path().join("replaced");
    std::fs::create_dir(&replaced).unwrap();
    let mut watcher = ReplacingWatcher {
        target: replaced.clone(),
    };
    let changes_result = changes(
        &mut watcher,
        root.path(),
        &config(crate::config::LspServerKind::RustAnalyzer, &["rs"], &[]),
        vec![Ok(Event::new(EventKind::Create(
            notify::event::CreateKind::Folder,
        ))
        .add_path(replaced))],
        &|path, err| {
            reports
                .borrow_mut()
                .push((path.to_path_buf(), err.to_owned()));
        },
    );
    assert!(changes_result.is_none());
    assert!(
        reports.borrow().is_empty(),
        "NotADirectory during register_created must be ignored silently: {:?}",
        reports.borrow()
    );

    if nix::unistd::geteuid().as_raw() != 0 {
        use std::os::unix::fs::PermissionsExt;

        struct RecordingWatcher(Vec<PathBuf>);
        impl notify::Watcher for RecordingWatcher {
            fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
                unreachable!()
            }
            fn watch(&mut self, path: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
                self.0.push(path.to_path_buf());
                Ok(())
            }
            fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
                Ok(())
            }
            fn kind() -> notify::WatcherKind {
                notify::WatcherKind::PollWatcher
            }
        }
        struct PermissionDeniedWatcher;
        impl notify::Watcher for PermissionDeniedWatcher {
            fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
                unreachable!()
            }
            fn watch(&mut self, _: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
                Err(notify::Error::new(notify::ErrorKind::Io(
                    std::io::Error::from_raw_os_error(nix::libc::EACCES),
                )))
            }
            fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
                Ok(())
            }
            fn kind() -> notify::WatcherKind {
                notify::WatcherKind::PollWatcher
            }
        }
        struct RestoreMode(PathBuf);
        impl Drop for RestoreMode {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
            }
        }

        let tree = tempfile::tempdir().unwrap();
        let denied = tree.path().join("denied");
        let sibling = tree.path().join("sibling");
        std::fs::create_dir(&denied).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000)).unwrap();
        let _restore = RestoreMode(denied.clone());
        let mut recording = RecordingWatcher(Vec::new());
        let reported = std::cell::RefCell::new(Vec::new());
        register(&mut recording, tree.path(), &|path, err| {
            reported
                .borrow_mut()
                .push((path.to_path_buf(), err.to_owned()));
        });
        assert!(
            recording.0.contains(&sibling),
            "sibling directory must still be watched when another subdir fails read_dir"
        );
        let reported = reported.into_inner();
        assert!(
            reported.iter().any(|(path, _)| path == &denied),
            "unreadable subdir must be reported: {reported:?}"
        );

        let created_reports = std::cell::RefCell::new(Vec::new());
        let mut created_watcher = RecordingWatcher(Vec::new());
        let _ = changes(
            &mut created_watcher,
            tree.path(),
            &config(crate::config::LspServerKind::RustAnalyzer, &["rs"], &[]),
            vec![Ok(Event::new(EventKind::Create(
                notify::event::CreateKind::Folder,
            ))
            .add_path(denied.clone()))],
            &|path, err| {
                created_reports
                    .borrow_mut()
                    .push((path.to_path_buf(), err.to_owned()));
            },
        );
        let created_reports = created_reports.into_inner();
        assert_eq!(
            created_reports.len(),
            1,
            "unreadable newly created directory must report once, got {created_reports:?}"
        );
        assert_eq!(created_reports[0].0, denied);

        let watch_denied_reports = std::cell::RefCell::new(Vec::new());
        let _ = changes(
            &mut PermissionDeniedWatcher,
            tree.path(),
            &config(crate::config::LspServerKind::RustAnalyzer, &["rs"], &[]),
            vec![Ok(Event::new(EventKind::Create(
                notify::event::CreateKind::Folder,
            ))
            .add_path(denied.clone()))],
            &|path, err| {
                watch_denied_reports
                    .borrow_mut()
                    .push((path.to_path_buf(), err.to_owned()));
            },
        );
        let watch_denied_reports = watch_denied_reports.into_inner();
        assert_eq!(
            watch_denied_reports.len(),
            1,
            "unreadable directory whose watch also fails must report once, got {watch_denied_reports:?}"
        );
        assert_eq!(watch_denied_reports[0].0, denied);
    }
}

#[test]
fn register_created_announces_files_when_watch_hits_max_files_watch() {
    struct MaxFilesWatcher;
    impl notify::Watcher for MaxFilesWatcher {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            unreachable!()
        }
        fn watch(&mut self, _: &Path, _: notify::RecursiveMode) -> notify::Result<()> {
            Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch))
        }
        fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
            Ok(())
        }
        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::PollWatcher
        }
    }

    let root = tempfile::tempdir().unwrap();
    let created = root.path().join("new");
    let sub = created.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let late = created.join("late.rs");
    let deep = sub.join("deep.rs");
    std::fs::write(&late, "fn late() {}").unwrap();
    std::fs::write(&deep, "fn deep() {}").unwrap();

    let reports = std::cell::RefCell::new(Vec::new());
    let output = changes(
        &mut MaxFilesWatcher,
        root.path(),
        &config(crate::config::LspServerKind::RustAnalyzer, &["rs"], &[]),
        vec![Ok(Event::new(EventKind::Create(
            notify::event::CreateKind::Folder,
        ))
        .add_path(created.clone()))],
        &|path, err| {
            reports
                .borrow_mut()
                .push((path.to_path_buf(), err.to_owned()));
        },
    )
    .expect("readable created directory must still announce files when watch fails");

    let uris: Vec<&str> = output["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["uri"].as_str().unwrap())
        .collect();
    let late_uri = url::Url::from_file_path(&late).unwrap();
    let deep_uri = url::Url::from_file_path(&deep).unwrap();
    assert!(
        uris.contains(&late_uri.as_str()),
        "expected {late_uri} in {uris:?}"
    );
    assert!(
        uris.contains(&deep_uri.as_str()),
        "expected {deep_uri} in {uris:?}"
    );
    let reports = reports.into_inner();
    assert_eq!(
        reports.len(),
        2,
        "expected one MaxFilesWatch report per directory, got {reports:?}"
    );
    assert!(reports.iter().any(|(path, _)| path == &created));
    assert!(reports.iter().any(|(path, _)| path == &sub));
}
