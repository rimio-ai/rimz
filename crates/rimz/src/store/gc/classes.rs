use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::collect::Sweep;
use super::{GcErr, GcPolicy, Result, is_real_dir, owner_is_live, read_dir_entries};
use crate::config::HistoryRetention;
use crate::disk::paths::Class;
use crate::disk::retention;

pub fn never_swept(class: Class, notes_retention: HistoryRetention) -> bool {
    match class {
        Class::Cache | Class::Shared => true,
        Class::TeamNotes => notes_retention == HistoryRetention::Forever,
        Class::Log
        | Class::Records
        | Class::Audit
        | Class::Owned
        | Class::Tmp
        | Class::Out
        | Class::Locks
        | Class::Sock
        | Class::Live
        | Class::Lanes
        | Class::Snapshots => false,
    }
}

pub(super) fn collect_state<Owner: Fn(&crate::agents::AgentState) -> Option<String>>(
    paths: &crate::StatePaths,
    policy: GcPolicy,
    dry_run: bool,
    watcher_is_live: &impl Fn(&str) -> std::io::Result<bool>,
    temp_owners: &impl Fn(&crate::store::snapshot::AgentRollup) -> Owner,
) -> Result<(Vec<super::ClassReport>, usize)> {
    let agents = {
        let _guard = (!dry_run)
            .then(|| crate::disk::lock::WorkspaceLock::acquire(&paths.workspace_lock))
            .transpose()?;
        match crate::store::snapshot::catch_up_rollup(paths) {
            Ok(rollup) => Some(rollup.agents),
            Err(err) => {
                tracing::warn!(workspace = %paths.dir_name, error = %err, "owned gc skipped with unreadable rollup");
                None
            }
        }
    };
    let mut classes = Vec::new();
    let mut waits_removed = 0;
    for class in Class::STATE {
        let mut sweep = Sweep::new(dry_run);
        let mut bytes_retained = None;
        let result = match class {
            Class::Log => collect_log_archives(
                &paths.events_archive_dir,
                retention::DEFAULT_RETENTION,
                &mut sweep,
            ),
            Class::Audit => {
                collect_audit(paths, &mut sweep).map(|bytes| bytes_retained = Some(bytes))
            }
            Class::TeamNotes => collect_team_notes(
                paths,
                policy.team_notes_retention,
                &mut sweep,
                &mut newest_entry_modified,
                &policy.team_notes_open,
            )
            .map(|bytes| bytes_retained = Some(bytes)),
            Class::Locks => super::collect::collect_locks(&paths.lock_path(""), &mut sweep),
            Class::Owned => match &agents {
                Some(agents) => collect_owned(paths, agents, &mut sweep),
                None => Ok(()),
            },
            Class::Tmp => match &agents {
                Some(agents) => collect_tmp(
                    paths,
                    agents,
                    policy.tmp_grace,
                    &temp_owners(agents),
                    &mut sweep,
                ),
                None => Ok(()),
            },
            Class::Out => collect_out(paths, watcher_is_live, &mut sweep, &mut waits_removed),
            Class::Records => sweep
                .remove_file_if_exists(&paths.retired_channels_record())
                .map(|_| ()),
            Class::Cache
            | Class::Shared
            | Class::Sock
            | Class::Live
            | Class::Lanes
            | Class::Snapshots => Ok(()),
        };
        if let Err(err) = result {
            tracing::warn!(workspace = %paths.dir_name, class = class.dir_name(), error = %err, "class gc stopped at unreadable state");
        }
        classes.push(sweep.tally().class_report(class.dir_name(), bytes_retained));
    }
    let mut sweep = Sweep::new(dry_run);
    if let Some(agents) = &agents
        && let Err(err) = collect_empty(paths, agents, &mut sweep)
    {
        tracing::warn!(workspace = %paths.dir_name, error = %err, "empty-dir gc stopped at unreadable state");
    }
    classes.push(sweep.tally().class_report("empty", None));
    let mut sweep = Sweep::new(dry_run);
    let bytes_retained = match collect_transcript(paths, policy.transcript_retention, &mut sweep) {
        Ok(bytes) => Some(bytes),
        Err(err) => {
            tracing::warn!(workspace = %paths.dir_name, error = %err, "transcript gc stopped at unreadable state");
            None
        }
    };
    classes.push(sweep.tally().class_report("transcript", bytes_retained));
    Ok((classes, waits_removed))
}

fn collect_log_archives(dir: &Path, ttl: Duration, sweep: &mut Sweep) -> Result<()> {
    for entry in read_dir_entries(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !crate::store::event_log::is_archive_name(&path) {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => return Err(GcErr::io(&path)(source)),
        };
        if file_type.is_file() && super::collect::is_older_than(&path, ttl)? {
            sweep.remove_file_if_exists(&path)?;
        }
    }
    Ok(())
}

fn collect_audit(paths: &crate::StatePaths, sweep: &mut Sweep) -> Result<u64> {
    let dir = paths.audit_path("");
    let mut files =
        sweep.files_under_except(&dir, &[&paths.transcript_dir, &paths.message_history_dir])?;
    files.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut bytes: u64 = files.iter().map(|(_, _, bytes)| bytes).sum();
    let now = SystemTime::now();
    for (path, modified, size) in files {
        if !expired(modified, now, retention::AUDIT_RETENTION)
            && bytes <= retention::AUDIT_MAX_BYTES
        {
            break;
        }
        sweep.remove_file_if_exists(&path)?;
        bytes = bytes.saturating_sub(size);
    }
    sweep.remove_empty_dirs(&dir, None)?;
    Ok(bytes)
}

fn collect_transcript(
    paths: &crate::StatePaths,
    retention: HistoryRetention,
    sweep: &mut Sweep,
) -> Result<u64> {
    let mut bytes = 0;
    for dir in [&paths.transcript_dir, &paths.message_history_dir] {
        if !is_real_dir(dir)? {
            continue;
        }
        if let HistoryRetention::Duration(ttl) = retention {
            super::collect::collect_ttl(dir, ttl, sweep)?;
        }
        bytes += sweep.retained_bytes(dir)?;
    }
    Ok(bytes)
}

fn expired(modified: SystemTime, now: SystemTime, grace: Duration) -> bool {
    now.duration_since(modified).is_ok_and(|age| age > grace)
}

fn collect_team_notes(
    paths: &crate::StatePaths,
    retention: HistoryRetention,
    sweep: &mut Sweep,
    newest: &mut impl FnMut(&Path) -> Result<Option<SystemTime>>,
    is_open: &impl Fn(&Path) -> bool,
) -> Result<u64> {
    let dir = &paths.team_notes_dir;
    if !is_real_dir(dir)? {
        return Ok(0);
    }
    let mut bytes = sweep.retained_bytes(dir)?;
    let HistoryRetention::Duration(ttl) = retention else {
        return Ok(bytes);
    };
    let now = SystemTime::now();
    let folders = crate::store::notes::enumerate(dir).map_err(GcErr::read_dir(dir))?;
    let dry_run = sweep.is_dry_run();
    let closed_guard = |run: &Path| -> Result<Option<Option<crate::disk::lock::WorkspaceLock>>> {
        let Ok(manifest) = crate::store::notes::Manifest::read(run) else {
            return Ok(None);
        };
        let guard = if dry_run {
            None
        } else {
            let runtime = crate::RuntimePaths::for_state(paths)?;
            Some(crate::disk::lock::WorkspaceLock::acquire(
                &runtime.board_lock(&manifest.checkout),
            )?)
        };
        Ok((!is_open(run)).then_some(guard))
    };
    for path in folders.runs {
        if newest(&path)?.is_none_or(|modified| !expired(modified, now, ttl))
            || closed_guard(&path)?.is_none()
        {
            continue;
        }
        let files = sweep.files_under(&path)?;
        let mut guard = None;
        let removed = sweep.remove_tree_if(&path, files.len(), || {
            guard = closed_guard(&path)?;
            Ok(guard.is_some()
                && newest(&path)?.is_some_and(|modified| expired(modified, SystemTime::now(), ttl)))
        })?;
        drop(guard);
        if removed {
            bytes = bytes.saturating_sub(files.iter().map(|(_, _, bytes)| bytes).sum());
        }
    }
    for date in folders.dates {
        sweep.remove_dir_if_empty(&date)?;
    }
    Ok(bytes)
}

fn newest_entry_modified(path: &Path) -> Result<Option<SystemTime>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(GcErr::io(path)(source)),
    };
    let mut newest = metadata.modified().map_err(GcErr::io(path))?;
    if metadata.is_dir() {
        for entry in read_dir_entries(path)? {
            if let Some(modified) = newest_entry_modified(&entry?.path())? {
                newest = newest.max(modified);
            }
        }
    }
    Ok(Some(newest))
}

fn owned_expired(
    agent: Option<&crate::agents::AgentState>,
    modified: SystemTime,
    now: SystemTime,
) -> bool {
    if !expired(modified, now, retention::OWNED_GRACE) {
        return false;
    }
    let Some(agent) = agent else {
        return true;
    };
    if owner_is_live(agent) {
        return false;
    }
    agent
        .ended_at
        .and_then(|ended| SystemTime::try_from(ended).ok())
        .is_some_and(|ended| expired(ended, now, retention::OWNED_GRACE))
}

fn collect_units(
    dir: &Path,
    agents: &crate::store::snapshot::AgentRollup,
    sweep: &mut Sweep,
) -> Result<()> {
    let now = SystemTime::now();
    let holders = crate::agents::state::LaunchHolders::new(agents.iter());
    for entry in read_dir_entries(dir)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(GcErr::io(&path))?;
        if !metadata.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let agent = agents
            .iter()
            .filter(|agent| agent.name.as_deref().is_some_and(|handle| name == handle))
            .filter(|agent| !holders.replaced(agent))
            .max_by_key(|agent| agent.last_seen);
        let mut modified = metadata.modified().map_err(GcErr::io(&path))?;
        for child in read_dir_entries(&path)? {
            let child_path = child?.path();
            let child_modified = fs::symlink_metadata(&child_path)
                .and_then(|metadata| metadata.modified())
                .map_err(GcErr::io(&child_path))?;
            modified = modified.max(child_modified);
        }
        if owned_expired(agent, modified, now) {
            sweep.remove_tree(&path)?;
        }
    }
    Ok(())
}

fn collect_owned(
    paths: &crate::StatePaths,
    agents: &crate::store::snapshot::AgentRollup,
    sweep: &mut Sweep,
) -> Result<()> {
    collect_owned_with(paths, agents, sweep, Sweep::remove_tree)
}

fn collect_owned_with(
    paths: &crate::StatePaths,
    agents: &crate::store::snapshot::AgentRollup,
    sweep: &mut Sweep,
    mut remove_tree: impl FnMut(&mut Sweep, &Path) -> Result<()>,
) -> Result<()> {
    collect_units(&paths.agents_dir, agents, sweep)?;
    let guard = (!sweep.is_dry_run())
        .then(|| crate::disk::lock::WorkspaceLock::acquire(&paths.workspace_lock))
        .transpose()?;
    for run in crate::store::run::listing(&paths.runs_dir)?.iter() {
        let path = crate::store::run::run_path(&paths.runs_dir, &run.run_id);
        if run.status.is_terminal() && super::collect::is_older_than(&path, retention::OWNED_GRACE)?
        {
            sweep.remove_file_if_exists(&path)?;
        }
    }
    let now = jiff::Timestamp::now();
    for call in crate::store::call::list(paths)? {
        let path = crate::store::call::call_path(paths, &call.launch_id);
        let live = |seat: &crate::store::call::Seat| {
            agents.iter().any(|agent| {
                agent.kind == seat.kind
                    && agent.launch_key() == &seat.launch_id
                    && agent.ended_at.is_none()
            })
        };
        if !call.seats.iter().any(live)
            && call.deadline.is_none_or(|deadline| deadline <= now)
            && super::collect::is_older_than(&path, retention::OWNED_GRACE)?
        {
            sweep.remove_file_if_exists(&path)?;
        }
    }
    let runs_dir = paths.workflow_runs_dir();
    let entries = match std::fs::read_dir(&runs_dir) {
        Ok(entries) => entries.collect::<std::io::Result<Vec<_>>>(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
    .map_err(GcErr::io(&runs_dir))?;
    let mut workflow_run_removals = Vec::new();
    for entry in entries {
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(GcErr::io(&path)(error)),
        };
        if !file_type.is_dir() {
            if super::collect::is_older_than(&path, retention::OWNED_GRACE)? {
                sweep.remove_file_if_exists(&path)?;
            }
            continue;
        }
        let id = entry
            .file_name()
            .to_str()
            .and_then(|name| crate::ids::WorkflowRunId::parse(name).ok());
        let record = match id.map(|id| crate::store::workflow_run::load(&paths.workflow_run(&id))) {
            Some(Err(_)) => continue,
            Some(Ok(record)) => record,
            None => None,
        };
        let aged = match &record {
            Some(record) if record.needs_tick() => continue,
            Some(_) => path.join("record.json"),
            None => path.clone(),
        };
        if !super::collect::is_older_than(&aged, retention::OWNED_GRACE)? {
            continue;
        }
        if sweep.is_dry_run() {
            workflow_run_removals.push(path);
            continue;
        }
        let detached = runs_dir.join(format!(".gc-removing.{}", uuid::Uuid::now_v7().simple()));
        match fs::rename(&path, &detached) {
            Ok(()) => {
                if let Ok(file) = fs::File::open(&detached) {
                    let _ = file.set_modified(SystemTime::now());
                }
                workflow_run_removals.push(detached);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(GcErr::io(&path)(error)),
        }
    }
    drop(guard);
    let mut first_error = None;
    for path in workflow_run_removals {
        if let Err(error) = remove_tree(sweep, &path)
            && first_error.is_none()
        {
            first_error = Some(error);
        }
    }
    if let Some(error) = first_error {
        return Err(error);
    }
    for home in paths
        .workflow_runs()?
        .into_iter()
        .chain(paths.finished_workflow_runs()?)
    {
        let aged = if home.record.try_exists().map_err(GcErr::io(&home.record))? {
            &home.record
        } else {
            &home.home
        };
        if super::collect::is_older_than(aged, retention::OWNED_GRACE)? {
            remove_tree(sweep, &home.home)?;
        }
    }
    Ok(())
}

fn collect_tmp(
    paths: &crate::StatePaths,
    agents: &crate::store::snapshot::AgentRollup,
    tmp_grace: Duration,
    temp_owner: &impl Fn(&crate::agents::AgentState) -> Option<String>,
    sweep: &mut Sweep,
) -> Result<()> {
    let now = SystemTime::now();
    for unit in super::tmp_inventory(paths, agents, temp_owner)? {
        if !unit.past_grace(now, tmp_grace) {
            continue;
        }
        if let Err(error) = sweep.remove_tree(&unit.path) {
            tracing::warn!(path = %unit.path.display(), %error, "tmp gc skipped inaccessible unit");
        }
    }
    Ok(())
}

fn collect_empty(
    paths: &crate::StatePaths,
    agents: &crate::store::snapshot::AgentRollup,
    sweep: &mut Sweep,
) -> Result<()> {
    let dir = paths.empty_room_dir();
    for parent in [paths.empty_dir_root(), dir.clone()] {
        if !is_real_dir(&parent)? {
            return Ok(());
        }
    }
    let resolved_dir = dir.canonicalize().map_err(GcErr::io(&dir))?;
    collect_empty_agent_dirs(
        &dir,
        |path| {
            agents.iter().any(|agent| {
                agent
                    .worktree_path
                    .as_deref()
                    .map(Path::new)
                    .is_some_and(|recorded| {
                        recorded.file_name() == path.file_name()
                            && recorded
                                .parent()
                                .and_then(|parent| parent.canonicalize().ok())
                                .as_deref()
                                == Some(resolved_dir.as_path())
                    })
            })
        },
        sweep,
    )
    .map(|_| ())
}

pub(super) fn collect_empty_agent_dirs(
    dir: &Path,
    retained: impl Fn(&Path) -> bool,
    sweep: &mut Sweep,
) -> Result<usize> {
    let mut kept = 0;
    for entry in read_dir_entries(dir)? {
        let path = entry?.path();
        let metadata = fs::symlink_metadata(&path).map_err(GcErr::io(&path))?;
        if !metadata.is_dir() || retained(&path) {
            continue;
        }
        let modified = metadata.modified().map_err(GcErr::io(&path))?;
        if expired(modified, SystemTime::now(), retention::OWNED_GRACE) {
            sweep.remove_tree(&path)?;
        } else {
            kept += 1;
        }
    }
    Ok(kept)
}

fn collect_out(
    paths: &crate::StatePaths,
    watcher_is_live: &impl Fn(&str) -> std::io::Result<bool>,
    sweep: &mut Sweep,
    waits_removed: &mut usize,
) -> Result<()> {
    let runs = {
        let _guard = (!sweep.is_dry_run())
            .then(|| crate::disk::lock::WorkspaceLock::acquire(&paths.workspace_lock))
            .transpose()?;
        crate::store::run::listing(&paths.runs_dir)?
    };
    let now = SystemTime::now();
    for (path, modified, _) in sweep.files_under(&paths.out_dir)? {
        if path
            .extension()
            .is_none_or(|extension| extension != "output")
            || !expired(modified, now, retention::OWNED_GRACE)
        {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        let is_wait = crate::agents::petname::WAIT_NAME_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix));
        if is_wait {
            let verdict = path.with_extension("").join("verdict.json");
            match fs::symlink_metadata(&verdict) {
                Ok(meta) => {
                    let verdict_modified = meta.modified().map_err(GcErr::io(&verdict))?;
                    if !expired(modified.max(verdict_modified), now, retention::OWNED_GRACE) {
                        continue;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(GcErr::io(&verdict)(source)),
            }
        }
        let live = if is_wait {
            watcher_is_live(name).map_err(GcErr::io(&path))?
        } else {
            let agent = name.split_once('.').map_or(name, |(agent, _)| agent);
            runs.iter()
                .any(|run| run.agent_name.as_deref() == Some(agent))
        };
        if !live {
            if sweep.remove_file_if_exists(&path)? {
                *waits_removed += usize::from(is_wait);
            }
            let context = path.with_extension("");
            if is_wait && context.is_dir() {
                sweep.remove_tree(&context)?;
            }
        }
    }
    sweep.remove_empty_dirs(&paths.out_dir, None)
}

#[cfg(test)]
#[path = "classes_tests.rs"]
mod tests;
