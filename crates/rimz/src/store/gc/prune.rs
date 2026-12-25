use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::disk::usage::dir_size;
use crate::ids::{WorkspaceDirName, WorkspaceId};
use crate::workspace::record;

use super::classes::collect_empty_agent_dirs;
use super::collect::Sweep;
use super::{GcErr, Result, is_real_dir, read_dir_entries};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PruneReason {
    ProjectRootGone,
    AbandonedScaffold,
    IncompatibleLayout,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovedWorkspace {
    pub workspace_id: Option<WorkspaceId>,
    pub dir_name: String,
    pub reason: PruneReason,
    pub bytes: u64,
    pub project_root: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedWorkspace {
    pub dir_name: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkspacePruneReport {
    pub removed: Vec<RemovedWorkspace>,
    pub failed: Vec<FailedWorkspace>,
    pub kept: usize,
    pub retained_unreadable: Vec<(String, String)>,
    pub empty_dirs: Vec<OrphanEmptyTree>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrphanEmptyTree {
    pub dir_name: String,
    pub files_removed: usize,
    pub bytes: u64,
    pub agent_dirs_kept: usize,
}

impl WorkspacePruneReport {
    pub fn bytes_removed(&self) -> u64 {
        self.removed
            .iter()
            .map(|removed| removed.bytes)
            .chain(self.empty_dirs.iter().map(|tree| tree.bytes))
            .fold(0_u64, u64::saturating_add)
    }
}

#[must_use = "maintenance report; surface it to the caller"]
pub(super) fn prune_dead_workspaces_under(
    workspaces_root: &Path,
    runtime_workspaces_root: &Path,
    empty_root: &Path,
    dry_run: bool,
) -> Result<WorkspacePruneReport> {
    let mut report = WorkspacePruneReport::default();
    for entry in read_dir_entries(workspaces_root)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => return Err(GcErr::io(&path)(source)),
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let runtime_dir = runtime_workspaces_root.join(&name);

        match classify_workspace(&path) {
            Verdict::Keep => report.kept += 1,
            Verdict::Retain(err) => report
                .retained_unreadable
                .push((name.to_string_lossy().into_owned(), err)),
            Verdict::Remove(reason, project_root, workspace_id) => {
                let bytes = dir_size(&path).saturating_add(dir_size(&runtime_dir));
                if !dry_run {
                    let state = remove_state_dir(&path);
                    let runtime = remove_dir_all_if_exists(&runtime_dir);
                    if let Err(err) = state.and(runtime) {
                        report.failed.push(FailedWorkspace {
                            dir_name: name.to_string_lossy().into_owned(),
                            error: err.to_string(),
                        });
                        continue;
                    }
                }
                report.removed.push(RemovedWorkspace {
                    workspace_id,
                    dir_name: name.to_string_lossy().into_owned(),
                    reason,
                    bytes,
                    project_root,
                });
            }
        }
    }
    let pruned = report
        .removed
        .iter()
        .map(|row| row.dir_name.as_str())
        .collect();
    report.empty_dirs = collect_orphan_empty_trees(workspaces_root, empty_root, &pruned, dry_run)
        .unwrap_or_else(|err| {
            tracing::warn!(error = %err, "machine gc skipped the empty-dir root");
            Vec::new()
        });
    Ok(report)
}

fn collect_orphan_empty_trees(
    workspaces_root: &Path,
    empty_root: &Path,
    pruned: &BTreeSet<&str>,
    dry_run: bool,
) -> Result<Vec<OrphanEmptyTree>> {
    if !is_real_dir(empty_root)? {
        return Ok(Vec::new());
    }
    let mut entries = read_dir_entries(empty_root)?.collect::<Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut trees = Vec::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(WorkspaceDirName::parse) else {
            continue;
        };
        match collect_orphan_empty_tree(workspaces_root, &entry.path(), &name, pruned, dry_run) {
            Ok(Some(tree)) => trees.push(tree),
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(workspace = %name, error = %err, "machine gc skipped an inaccessible empty-dir tree");
            }
        }
    }
    Ok(trees)
}

fn collect_orphan_empty_tree(
    workspaces_root: &Path,
    path: &Path,
    name: &WorkspaceDirName,
    pruned: &BTreeSet<&str>,
    dry_run: bool,
) -> Result<Option<OrphanEmptyTree>> {
    let metadata = fs::symlink_metadata(path).map_err(GcErr::io(path))?;
    if !metadata.is_dir() {
        return Ok(None);
    }
    let store_absent = matches!(
        fs::symlink_metadata(workspaces_root.join(name.as_str())),
        Err(err) if err.kind() == io::ErrorKind::NotFound
    );
    if !pruned.contains(name.as_str()) && !store_absent {
        return Ok(None);
    }
    let mut sweep = Sweep::new(dry_run);
    sweep.remember_dir_size(path);
    let agent_dirs_kept = collect_empty_agent_dirs(path, |_| false, &mut sweep)?;
    sweep.remove_dir_if_empty(path)?;
    let tally = sweep.tally();
    Ok(Some(OrphanEmptyTree {
        dir_name: name.to_string(),
        files_removed: tally.files_removed,
        bytes: tally.bytes_removed,
        agent_dirs_kept,
    }))
}

enum Verdict {
    Keep,
    Retain(String),
    Remove(PruneReason, Option<PathBuf>, Option<WorkspaceId>),
}

fn classify_workspace(path: &Path) -> Verdict {
    if let Err(crate::disk::paths::PathErr::Layout { .. }) =
        crate::disk::paths::check_workspace_layout(path)
    {
        return Verdict::Remove(PruneReason::IncompatibleLayout, None, None);
    }
    match record::read(&path.join("workspace.json")) {
        Ok(record) if record.project_root.exists() => Verdict::Keep,
        Ok(record) => Verdict::Remove(
            PruneReason::ProjectRootGone,
            Some(record.project_root),
            Some(record.workspace_id),
        ),
        Err(record::WorkspaceRecordErr::Layout(_)) => {
            Verdict::Remove(PruneReason::IncompatibleLayout, None, None)
        }
        Err(err) if workspace_has_history(path) => Verdict::Retain(err.to_string()),
        Err(_) => Verdict::Remove(PruneReason::AbandonedScaffold, None, None),
    }
}

fn workspace_has_history(path: &Path) -> bool {
    let history = crate::StatePaths::history_paths(path);
    history.events_log.exists() || dir_has_entries(&history.events_archive_dir)
}

fn dir_has_entries(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some())
}

fn remove_state_dir(path: &Path) -> Result<()> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(GcErr::io(path)(source)),
    };
    let record = path.join("workspace.json");
    let mut result = Ok(());
    for entry in entries {
        let entry = entry.map_err(GcErr::io(path))?;
        let child = entry.path();
        if child == record {
            continue;
        }
        let removed = if entry.file_type().map_err(GcErr::io(path))?.is_dir() {
            remove_dir_all_if_exists(&child)
        } else {
            remove_file_if_exists(&child)
        };
        result = result.and(removed);
    }
    result?;
    remove_file_if_exists(&record)?;
    remove_dir_all_if_exists(path)
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(GcErr::io(path)(source)),
    }
}

fn remove_dir_all_if_exists(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(GcErr::io(path)(source)),
    }
}

#[cfg(test)]
mod tests;
