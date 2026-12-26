use notify::event::{ModifyKind, RenameMode};
use notify::{Event, EventKind};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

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
) {
    if !watch_directory(watcher, directory, report) {
        return;
    }
    for entry in directory_entries(directory, report) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                if !is_vanished_directory(&error) {
                    report(directory, &error.to_string());
                }
                continue;
            }
        };
        if excluded(Path::new(&entry.file_name())) {
            continue;
        }
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) => {
                if !is_vanished_directory(&error) {
                    report(&path, &error.to_string());
                }
                continue;
            }
        };
        if file_type.is_dir() {
            register(watcher, &path, report);
        }
    }
}

fn is_vanished_directory(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

fn watch_directory(
    watcher: &mut impl notify::Watcher,
    directory: &Path,
    report: &impl Fn(&Path, &str),
) -> bool {
    if let Err(error) = watcher.watch(directory, notify::RecursiveMode::NonRecursive) {
        match &error.kind {
            notify::ErrorKind::PathNotFound => {}
            notify::ErrorKind::Io(error) if is_vanished_directory(error) => {}
            _ => report(directory, &error.to_string()),
        }
        return false;
    }
    true
}

fn directory_entries(
    directory: &Path,
    report: &impl Fn(&Path, &str),
) -> impl Iterator<Item = std::io::Result<std::fs::DirEntry>> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => Some(entries),
        Err(error) if is_vanished_directory(&error) => None,
        Err(error) => {
            report(directory, &error.to_string());
            None
        }
    };
    entries.into_iter().flatten()
}

fn register_created(
    watcher: &mut impl notify::Watcher,
    root: &Path,
    mut events: Vec<Event>,
    report: &impl Fn(&Path, &str),
) -> Vec<Event> {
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
                directories.push(path.clone());
            }
        }
    }
    while let Some(directory) = directories.pop() {
        if !watched.insert(directory.clone()) {
            continue;
        }
        let watched_ok = watch_directory(watcher, &directory, report);
        let read_report = |path: &Path, error: &str| {
            if watched_ok {
                report(path, error);
            }
        };
        for entry in directory_entries(&directory, &read_report) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    if !is_vanished_directory(&error) {
                        report(&directory, &error.to_string());
                    }
                    continue;
                }
            };
            if excluded(Path::new(&entry.file_name())) {
                continue;
            }
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(error) => {
                    if !is_vanished_directory(&error) {
                        report(&path, &error.to_string());
                    }
                    continue;
                }
            };
            if file_type.is_dir() {
                directories.push(path);
            } else if file_type.is_file() {
                events.push(
                    Event::new(EventKind::Create(notify::event::CreateKind::File)).add_path(path),
                );
            }
        }
    }
    events
}

pub(super) fn changes(
    watcher: &mut impl notify::Watcher,
    root: &Path,
    config: &crate::config::LspServerConfig,
    batch: Vec<notify::Result<Event>>,
    report: &impl Fn(&Path, &str),
) -> Option<Value> {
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
    let events = register_created(watcher, root, events, report);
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
    (!changes.is_empty()).then(|| json!({"changes": changes}))
}

#[cfg(test)]
mod tests;
