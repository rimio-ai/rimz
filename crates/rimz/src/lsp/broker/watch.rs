use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn excluded(path: &Path) -> bool {
    path.components().any(|part| {
        matches!(
            part.as_os_str().to_str(),
            Some(
                ".git"
                    | "target"
                    | "node_modules"
                    | ".venv"
                    | "venv"
                    | "__pycache__"
                    | ".tox"
                    | ".nox"
                    | ".mypy_cache"
                    | ".pytest_cache"
                    | ".ruff_cache"
            )
        )
    })
}

pub(super) fn register(
    watcher: &mut impl notify::Watcher,
    directory: &Path,
    report: &impl Fn(&Path, &str),
) -> crate::lsp::Result<()> {
    let mut watched = HashSet::new();
    register_into(watcher, directory, report, &mut watched)
}

fn watch_directory(
    watcher: &mut impl notify::Watcher,
    directory: &Path,
    report: &impl Fn(&Path, &str),
) -> bool {
    if let Err(error) = watcher.watch(directory, notify::RecursiveMode::NonRecursive) {
        match &error.kind {
            notify::ErrorKind::PathNotFound => {}
            notify::ErrorKind::Io(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => report(directory, &error.to_string()),
        }
        return false;
    }
    true
}

fn register_into(
    watcher: &mut impl notify::Watcher,
    directory: &Path,
    report: &impl Fn(&Path, &str),
    watched: &mut HashSet<PathBuf>,
) -> crate::lsp::Result<()> {
    if !watched.insert(directory.to_path_buf()) {
        return Ok(());
    }
    if !watch_directory(watcher, directory, report) {
        return Ok(());
    }
    for entry in directory_entries(directory, report)? {
        let entry = entry?;
        if !excluded(Path::new(&entry.file_name())) && entry.file_type()?.is_dir() {
            register_into(watcher, &entry.path(), report, watched)?;
        }
    }
    Ok(())
}

fn directory_entries(
    directory: &Path,
    report: &impl Fn(&Path, &str),
) -> std::io::Result<impl Iterator<Item = std::io::Result<std::fs::DirEntry>>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            report(directory, &error.to_string());
            None
        }
        Err(error) => return Err(error),
    };
    Ok(entries.into_iter().flatten())
}

fn register_created(
    watcher: &mut impl notify::Watcher,
    root: &Path,
    mut events: Vec<Event>,
    report: &impl Fn(&Path, &str),
) -> crate::lsp::Result<Vec<Event>> {
    let mut watched = HashSet::new();
    let mut directories = Vec::new();
    for event in &events {
        if !matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_))
        ) {
            continue;
        }
        for path in &event.paths {
            if path
                .strip_prefix(root)
                .is_ok_and(|relative| !excluded(relative))
                && path
                    .symlink_metadata()
                    .is_ok_and(|metadata| metadata.is_dir())
            {
                register_into(watcher, path, report, &mut watched)?;
                directories.push(path.clone());
            }
        }
    }
    while let Some(directory) = directories.pop() {
        if watched.insert(directory.clone()) {
            watch_directory(watcher, &directory, report);
        }
        for entry in directory_entries(&directory, report)? {
            let entry = entry?;
            if excluded(Path::new(&entry.file_name())) {
                continue;
            }
            if entry.file_type()?.is_dir() {
                directories.push(entry.path());
            } else if entry.file_type()?.is_file() {
                events.push(
                    Event::new(EventKind::Create(notify::event::CreateKind::File))
                        .add_path(entry.path()),
                );
            }
        }
    }
    Ok(events)
}

pub(super) fn changes(
    watcher: &mut impl notify::Watcher,
    root: &Path,
    config: &crate::config::LspServerConfig,
    batch: Vec<notify::Result<Event>>,
    report: &impl Fn(&Path, &str),
) -> crate::lsp::Result<Option<Value>> {
    use crate::config::LspServerKind;
    let events = batch
        .into_iter()
        .filter_map(|event| match event {
            Ok(event) => Some(event),
            Err(error) => {
                report(root, &error.to_string());
                None
            }
        })
        .collect();
    let events = register_created(watcher, root, events, report)?;
    let config_files: &[&str] = match config.resolved_kind() {
        LspServerKind::Pyright | LspServerKind::Basedpyright => {
            &["pyrightconfig.json", "pyproject.toml"]
        }
        LspServerKind::Ruff => &["pyproject.toml", "ruff.toml", ".ruff.toml"],
        LspServerKind::Ty => &["ty.toml", "pyproject.toml"],
        LspServerKind::RustAnalyzer | LspServerKind::Generic => &[],
    };
    let mut changes = Vec::new();
    for event in events {
        for (index, path) in event.paths.iter().enumerate() {
            let Ok(relative) = path.strip_prefix(root) else {
                continue;
            };
            let deleted_tree = matches!(
                event.kind,
                EventKind::Remove(notify::event::RemoveKind::Folder)
            ) || matches!(
                event.kind,
                EventKind::Modify(ModifyKind::Name(RenameMode::From))
            ) || (matches!(
                event.kind,
                EventKind::Modify(ModifyKind::Name(RenameMode::Both))
            ) && index == 0);
            let marker = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| config_files.contains(&name))
                || config.root_markers.iter().any(|marker| {
                    let marker_path = Path::new(marker);
                    relative == marker_path
                        || (marker_path.components().count() == 1
                            && path.file_name() == Some(marker_path.as_os_str()))
                });
            if excluded(relative)
                || (!deleted_tree
                    && !marker
                    && !path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| {
                            config.extensions.iter().any(|configured| configured == ext)
                        }))
            {
                continue;
            }
            let kind = match event.kind {
                EventKind::Create(_) => 1,
                EventKind::Remove(_) => 3,
                EventKind::Modify(ModifyKind::Name(RenameMode::From)) => 3,
                EventKind::Modify(ModifyKind::Name(RenameMode::To)) => 1,
                EventKind::Modify(ModifyKind::Name(RenameMode::Both)) => {
                    if index == 0 {
                        3
                    } else {
                        1
                    }
                }
                EventKind::Modify(_) => 2,
                _ => continue,
            };
            if let Ok(uri) = url::Url::from_file_path(path) {
                changes.push(json!({"uri": uri.as_str(), "type": kind}));
            }
        }
    }
    Ok((!changes.is_empty()).then(|| json!({"changes": changes})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_watch;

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
            )
            .unwrap();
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
                )
                .unwrap();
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
            let result = register(&mut RefusingWatcher(code), root.path(), &|path, error| {
                reports
                    .borrow_mut()
                    .push((path.to_owned(), error.to_owned()));
            });
            assert!(result.is_ok(), "watch registration must degrade, not crash");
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
        register(&mut watcher, root.path(), &|_, _| {}).unwrap();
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
        changes(&mut watcher, root.path(), &config, vec![event], &|_, _| {}).unwrap();
        std::fs::write(directory.join("saved.rs"), "fn saved() {}").unwrap();
        let event = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let output = changes(&mut watcher, root.path(), &config, vec![event], &|_, _| {})
            .unwrap()
            .unwrap();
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
            )
            .unwrap(),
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
        .unwrap()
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
        )
        .unwrap();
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
                Ok(
                    Event::new(EventKind::Create(notify::event::CreateKind::Folder))
                        .add_path(new_dir),
                ),
                Ok(
                    Event::new(EventKind::Create(notify::event::CreateKind::Folder))
                        .add_path(trigger_dir),
                ),
            ],
            &|_, _| {},
        )
        .unwrap()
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
}
