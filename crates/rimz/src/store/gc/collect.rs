use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::{GcErr, GcReport, Result, read_dir_entries, read_dir_if_exists};
use crate::disk::paths::Class;
use crate::ids::SidebarInstanceId;
use crate::wakeup::heartbeat::SidebarHeartbeat;

#[must_use = "maintenance report; surface it to the caller"]
pub(super) fn collect_runtime_under(
    state_root: &Path,
    runtime_root: &Path,
    shared_root: &Path,
    older_than: Duration,
    dry_run: bool,
    pruned: &BTreeSet<String>,
) -> Result<GcReport> {
    let mut report = GcReport::default();
    let mut sweep = Sweep::new(dry_run);
    for entry in read_dir_entries(runtime_root)? {
        let entry = entry?;
        let root = entry.path();
        if !root.is_dir() || pruned.contains(entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        let known = crate::disk::paths::check_workspace_layout(&state_root.join(entry.file_name()))
            .unwrap_or(false);
        collect_runtime_classes(&root, older_than, &mut sweep, &mut report)?;
        if !known {
            for class in Class::RUNTIME {
                sweep.remove_dir_if_empty(&class.path_under(&root))?;
            }
            sweep.remove_dir_if_empty(&root)?;
            let tally = sweep.take_tally();
            report.dirs_removed += tally.dirs_removed;
            report.bytes_removed = report.bytes_removed.saturating_add(tally.bytes_removed);
        }
    }
    collect_stale_probe_markers(shared_root, older_than, &mut sweep)?;
    let probes = sweep.take_tally();
    report.probe_markers_removed += probes.files_removed;
    report.bytes_removed = report.bytes_removed.saturating_add(probes.bytes_removed);

    Ok(report)
}

pub(super) fn collect_runtime_classes(
    workspace_root: &Path,
    older_than: Duration,
    sweep: &mut Sweep,
    report: &mut GcReport,
) -> Result<()> {
    sweep.remember_dir_size(workspace_root);
    report.runtime_roots_scanned += 1;
    let mut classes = Vec::new();
    for class in Class::RUNTIME {
        let dir = class.path_under(workspace_root);
        let tally = match class {
            Class::Live => {
                let heartbeats = collect_live(workspace_root, older_than, sweep)?;
                let tally = sweep.take_tally();
                report.heartbeat_files_removed += heartbeats;
                report.sidecar_files_removed += tally.files_removed - heartbeats;
                tally
            }
            Class::Sock => {
                collect_sock(&dir, sweep)?;
                let tally = sweep.take_tally();
                report.sidebar_sockets_removed += tally.files_removed;
                tally
            }
            Class::Lanes | Class::Snapshots => Tally::default(),
            _ => unreachable!("only runtime classes are selected above"),
        };
        report.dirs_removed += tally.dirs_removed;
        report.bytes_removed += tally.bytes_removed;
        classes.push(tally.class_report(class.dir_name(), None));
    }
    report.rooms.push(super::RoomReport {
        name: workspace_root
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        classes,
    });
    Ok(())
}

fn collect_live(workspace_root: &Path, class_ttl: Duration, sweep: &mut Sweep) -> Result<usize> {
    let dir = Class::Live.path_under(workspace_root);
    let heartbeat = dir.join("heartbeat");
    let telemetry = dir.join("agent-telemetry");
    let keep_telemetry = has_fresh_sidebar_heartbeat(&heartbeat, class_ttl)?;
    let mut heartbeats = 0;
    for (path, _, _) in sweep.files_under(&dir)? {
        if keep_telemetry && path.starts_with(&telemetry) {
            continue;
        }
        let is_heartbeat = path.parent() == Some(heartbeat.as_path())
            && SidebarHeartbeat::is_heartbeat_file(&path);
        let expired = if is_heartbeat {
            heartbeat_expired(&path, class_ttl, SystemTime::now)?
        } else {
            is_older_than(&path, class_ttl)?
        };
        if expired && sweep.remove_file_if_exists(&path)? && is_heartbeat {
            heartbeats += 1;
        }
    }
    sweep.remove_empty_dirs(&dir, keep_telemetry.then_some(telemetry.as_path()))?;
    Ok(heartbeats)
}

pub(super) fn collect_ttl(dir: &Path, ttl: Duration, sweep: &mut Sweep) -> Result<()> {
    for (path, _, _) in sweep.files_under(dir)? {
        if is_older_than(&path, ttl)? {
            sweep.remove_file_if_exists(&path)?;
        }
    }
    sweep.remove_empty_dirs(dir, None)
}

fn collect_sock(dir: &Path, sweep: &mut Sweep) -> Result<()> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};
    use nix::sys::socket::{AddressFamily, SockFlag, SockType, UnixAddr, connect, socket};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileTypeExt;

    for (path, _, _) in sweep.files_under(dir)? {
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => return Err(GcErr::io(&path)(source)),
        };
        if !metadata.file_type().is_socket()
            || !is_older_than(&path, crate::wakeup::heartbeat::SIDEBAR_HEARTBEAT_TTL)?
        {
            continue;
        }
        let address = UnixAddr::new(&path).map_err(GcErr::io(&path))?;
        for kind in [SockType::Datagram, SockType::Stream] {
            // nix has no non-blocking `SockFlag` on Darwin, so `fcntl` sets it portably.
            let probe = socket(AddressFamily::Unix, kind, SockFlag::empty(), None)
                .and_then(|probe| {
                    fcntl(&probe, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
                    Ok(probe)
                })
                .map_err(GcErr::io(&path))?;
            match connect(probe.as_raw_fd(), &address) {
                Err(nix::errno::Errno::EPROTOTYPE) => continue,
                Err(nix::errno::Errno::ECONNREFUSED) => {
                    sweep.remove_file_if_exists(&path)?;
                }
                _ => {}
            }
            break;
        }
    }
    sweep.remove_empty_dirs(dir, None)
}

fn collect_heartbeats(dir: &Path, sweep: &mut Sweep) -> Result<()> {
    for entry in read_dir_entries(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !SidebarHeartbeat::is_heartbeat_file(&path) {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => return Err(GcErr::io(&path)(source)),
        };
        if !file_type.is_dir()
            && heartbeat_expired(
                &path,
                crate::wakeup::heartbeat::SIDEBAR_HEARTBEAT_TTL,
                SystemTime::now,
            )?
        {
            sweep.remove_file_if_exists(&path)?;
        }
    }
    Ok(())
}

pub(crate) fn collect_runtime_claims(runtime: &crate::RuntimePaths) -> Result<()> {
    let mut sweep = Sweep::new(false);
    collect_heartbeats(&runtime.heartbeat_dir, &mut sweep)?;
    collect_sock(&runtime.sock_dir, &mut sweep)
}

pub(super) fn collect_locks(dir: &Path, sweep: &mut Sweep) -> Result<()> {
    for entry in read_dir_entries(dir)? {
        let entry = entry?;
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Lock subdirectories stay like class roots: a waiter reopening an
        // unlinked lock recreates only the file, never its parent.
        if file_type.is_dir() {
            collect_locks(&path, sweep)?;
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        if sweep.dry_run {
            sweep.tally.locks_would_check += 1;
            continue;
        }
        if let Some(bytes) = crate::disk::lease::remove_if_free(&path).map_err(GcErr::io(&path))? {
            sweep.record_removed(&path, bytes, 1, 0);
        }
    }
    Ok(())
}

/// Reap stale provider probe-throttle markers in the runtime `shared/` dir.
///
/// Live sessions re-touch these stamps within their throttle interval. Session
/// context stamps have a shorter dead-session TTL; other bounded probes use
/// `older_than`.
fn collect_stale_probe_markers(
    shared_dir: &Path,
    older_than: Duration,
    sweep: &mut Sweep,
) -> Result<()> {
    for entry in read_dir_entries(shared_dir)? {
        let entry = entry?;
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let path = entry.path();
        if is_probe_marker(name) && is_older_than(&path, older_than)? {
            sweep.remove_file_if_exists(&path)?;
        }
    }
    Ok(())
}

fn is_probe_marker(name: &str) -> bool {
    name.contains("-probe.")
        && !name.ends_with(".json")
        && !name.ends_with(".jsonl")
        && !name.ends_with(".lock")
}

fn has_fresh_sidebar_heartbeat(heartbeat_dir: &Path, older_than: Duration) -> Result<bool> {
    for entry in read_dir_entries(heartbeat_dir)? {
        let path = entry?.path();
        if SidebarHeartbeat::is_heartbeat_file(&path)
            && !heartbeat_expired(&path, older_than, SystemTime::now)?
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("sidebar.")?.strip_suffix(".json"))
                .is_some_and(|id| SidebarInstanceId::parse(id).is_ok())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Tally {
    pub(super) files_removed: usize,
    pub(super) dirs_removed: usize,
    pub(super) bytes_removed: u64,
    pub(super) locks_would_check: usize,
}

impl Tally {
    pub(super) fn class_report(
        self,
        class: &str,
        bytes_retained: Option<u64>,
    ) -> super::ClassReport {
        super::ClassReport {
            class: class.to_owned(),
            files_removed: self.files_removed,
            bytes_removed: self.bytes_removed,
            locks_would_check: self.locks_would_check,
            bytes_retained,
        }
    }
}

pub(super) struct Sweep {
    dry_run: bool,
    planned: HashSet<PathBuf>,
    dir_bytes: HashMap<PathBuf, u64>,
    tally: Tally,
}

impl Sweep {
    pub(super) fn new(dry_run: bool) -> Self {
        Self {
            dry_run,
            planned: HashSet::new(),
            dir_bytes: HashMap::new(),
            tally: Tally::default(),
        }
    }

    pub(super) fn tally(&self) -> Tally {
        self.tally
    }

    pub(super) fn take_tally(&mut self) -> Tally {
        std::mem::take(&mut self.tally)
    }

    pub(super) fn files_under(&mut self, dir: &Path) -> Result<Vec<(PathBuf, SystemTime, u64)>> {
        self.files_under_except(dir, &[])
    }

    pub(super) fn files_under_except(
        &mut self,
        dir: &Path,
        excluded: &[&Path],
    ) -> Result<Vec<(PathBuf, SystemTime, u64)>> {
        self.remember_dir_size(dir);
        let mut files = Vec::new();
        for entry in read_dir_entries(dir)? {
            let path = entry?.path();
            if excluded.contains(&path.as_path()) {
                continue;
            }
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(source) => return Err(GcErr::io(&path)(source)),
            };
            if metadata.is_dir() {
                files.extend(self.files_under_except(&path, excluded)?);
            } else {
                let modified = metadata.modified().map_err(GcErr::io(&path))?;
                files.push((path, modified, metadata.len()));
            }
        }
        Ok(files)
    }

    pub(super) fn retained_bytes(&mut self, dir: &Path) -> Result<u64> {
        Ok(self
            .files_under(dir)?
            .into_iter()
            .filter(|(path, _, _)| !self.planned.contains(path))
            .map(|(_, _, bytes)| bytes)
            .sum())
    }

    pub(super) fn remove_empty_dirs(&mut self, root: &Path, keep: Option<&Path>) -> Result<()> {
        let mut dirs: Vec<_> = self
            .dir_bytes
            .keys()
            .filter(|dir| {
                dir.as_path() != root
                    && dir.starts_with(root)
                    && keep.is_none_or(|keep| !dir.starts_with(keep))
            })
            .cloned()
            .collect();
        dirs.sort();
        for dir in dirs.into_iter().rev() {
            self.remove_dir_if_empty(&dir)?;
        }
        Ok(())
    }

    pub(super) fn remove_tree(&mut self, path: &Path) -> Result<()> {
        let files = self.files_under(path)?.len();
        self.remove_tree_if(path, files, || Ok(true)).map(|_| ())
    }

    pub(super) fn remove_tree_if(
        &mut self,
        path: &Path,
        files: usize,
        still_expired: impl FnOnce() -> Result<bool>,
    ) -> Result<bool> {
        let bytes = crate::disk::usage::dir_size(path);
        if !still_expired()? {
            return Ok(false);
        }
        if !self.dry_run {
            match fs::remove_dir_all(path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(source) => return Err(GcErr::io(path)(source)),
            }
        }
        self.record_removed(path, bytes, files, 0);
        Ok(true)
    }

    pub(super) fn remember_dir_size(&mut self, path: &Path) {
        if let Ok(meta) = fs::symlink_metadata(path) {
            self.dir_bytes.insert(path.to_path_buf(), meta.len());
        }
    }

    pub(super) fn remove_file_if_exists(&mut self, path: &Path) -> Result<bool> {
        let bytes = match fs::symlink_metadata(path) {
            Ok(meta) => meta.len(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(source) => return Err(GcErr::io(path)(source)),
        };
        if !self.dry_run {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
                Err(source) => return Err(GcErr::io(path)(source)),
            }
        }
        self.record_removed(path, bytes, 1, 0);
        Ok(true)
    }

    pub(super) fn remove_dir_if_empty(&mut self, path: &Path) -> Result<()> {
        let Some(entries) = read_dir_if_exists(path)? else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry.map_err(GcErr::read_dir(path))?;
            if !self.planned.contains(&entry.path()) {
                return Ok(());
            }
        }
        let bytes = match self.dir_bytes.get(path).copied() {
            Some(bytes) => bytes,
            None => match fs::symlink_metadata(path) {
                Ok(meta) => meta.len(),
                Err(err) if err.kind() == io::ErrorKind::NotFound => 0,
                Err(source) => return Err(GcErr::io(path)(source)),
            },
        };
        if !self.dry_run {
            match fs::remove_dir(path) {
                Ok(()) => {}
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) =>
                {
                    return Ok(());
                }
                Err(source) => return Err(GcErr::io(path)(source)),
            }
        }
        self.record_removed(path, bytes, 0, 1);
        Ok(())
    }

    fn record_removed(&mut self, path: &Path, bytes: u64, files: usize, dirs: usize) {
        self.planned.insert(path.to_path_buf());
        self.tally.bytes_removed = self.tally.bytes_removed.saturating_add(bytes);
        self.tally.files_removed += files;
        self.tally.dirs_removed += dirs;
    }
}

/// A file that vanished between the listing and the stat (a concurrent sweep
/// or an atomic publish renaming its temp) is not a candidate.
pub(super) fn is_older_than(path: &Path, older_than: Duration) -> Result<bool> {
    Ok(file_age(path, SystemTime::now)?.is_some_and(|age| age >= older_than))
}

fn file_age(path: &Path, now: impl FnOnce() -> SystemTime) -> Result<Option<Duration>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(GcErr::io(path)(source)),
    };
    let modified = meta.modified().map_err(GcErr::io(path))?;
    Ok(now().duration_since(modified).ok())
}

fn heartbeat_expired(path: &Path, ttl: Duration, now: impl FnOnce() -> SystemTime) -> Result<bool> {
    Ok(file_age(path, now)?.is_some_and(|age| age > ttl))
}

#[cfg(test)]
mod tests;
