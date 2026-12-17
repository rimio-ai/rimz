use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::agents::AgentState;
use crate::disk::atomic::{self, AtomicErr};
use crate::disk::lock::{LockErr, WorkspaceLock};
use crate::ids::{AgentSessionId, WorkspaceId};
use crate::proc::ProcessLiveness;

use super::{Host, LabelLimit, Owner, SystemHost};

const LAUNCH_RESERVATION_VERSION: u32 = 1;
const DIR_MODE: u32 = 0o700;

#[derive(Debug, thiserror::Error)]
pub enum LaunchReservationErr {
    #[error(
        "cannot write a launch reservation from a private PID namespace; rerun outside the sandbox"
    )]
    ForeignPidNamespace,
    #[error(transparent)]
    Lock(#[from] LockErr),
    #[error("writing a launch reservation: {0}")]
    Write(#[source] AtomicErr),
    #[error("writing launch start record: {0}")]
    WriteStart(#[source] AtomicErr),
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchReservationSeat {
    pub seat_id: AgentSessionId,
    pub workspace_id: WorkspaceId,
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct LaunchReservationRecord {
    version: u32,
    pub(super) seat_id: AgentSessionId,
    workspace_id: WorkspaceId,
    owner: Owner,
    pub(super) labels: Vec<String>,
    created_ms: u64,
}

#[derive(Deserialize)]
pub(super) struct VersionHeader {
    pub(super) version: u32,
}

enum ReservationRead {
    Valid(LaunchReservationRecord),
    Missing,
    Corrupt(String),
    NewerVersion(u32),
    Io(io::Error),
}

#[derive(Debug)]
pub(super) struct ReservedEntry {
    path: PathBuf,
    pub(super) seat_id: AgentSessionId,
    pub(super) labels: Vec<String>,
}

#[derive(Clone, Default)]
pub struct LaunchReservationGuard(Arc<LaunchReservationGuardInner>);

#[derive(Default)]
struct LaunchReservationGuardInner {
    host: Option<Arc<dyn Host>>,
    entries: Vec<ReservedEntry>,
    released: Mutex<bool>,
}

impl fmt::Debug for LaunchReservationGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let released = self
            .0
            .released
            .lock()
            .map(|done| *done)
            .unwrap_or_else(|err| *err.into_inner());
        f.debug_struct("LaunchReservationGuard")
            .field("entries", &self.0.entries)
            .field("released", &released)
            .finish()
    }
}

impl LaunchReservationGuard {
    fn new(host: Arc<dyn Host>, entries: Vec<ReservedEntry>) -> Self {
        Self(Arc::new(LaunchReservationGuardInner {
            host: Some(host),
            entries,
            released: Mutex::new(false),
        }))
    }

    #[must_use = "durability barrier; check the result"]
    pub fn commit(&self) -> Result<(), LaunchReservationErr> {
        let mut done = self
            .0
            .released
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *done {
            return Ok(());
        }
        if let Some(host) = &self.0.host
            && !self.0.entries.is_empty()
        {
            super::launch_starts::append_starts_in(host.as_ref(), &self.0.entries)?;
        }
        *done = true;
        for entry in &self.0.entries {
            remove_launch_reservation(&entry.path);
        }
        Ok(())
    }
}

impl Drop for LaunchReservationGuardInner {
    fn drop(&mut self) {
        if !*self
            .released
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
        {
            for entry in &self.entries {
                remove_launch_reservation(&entry.path);
            }
        }
    }
}

struct RollbackEntries(Vec<ReservedEntry>);

impl RollbackEntries {
    fn new(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }

    fn push(&mut self, entry: ReservedEntry) {
        self.0.push(entry);
    }

    fn into_entries(mut self) -> Vec<ReservedEntry> {
        std::mem::take(&mut self.0)
    }
}

impl Drop for RollbackEntries {
    fn drop(&mut self) {
        for entry in &self.0 {
            remove_launch_reservation(&entry.path);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelCensus {
    counts: BTreeMap<String, usize>,
}

impl LabelCensus {
    #[cfg(test)]
    pub(crate) fn from_counts(counts: BTreeMap<String, usize>) -> Self {
        Self { counts }
    }

    pub fn count(&self, label: &str) -> usize {
        self.counts.get(label).copied().unwrap_or(0)
    }
}

#[derive(Debug)]
pub(super) enum ReserveOutcome {
    Reserved(LaunchReservationGuard),
    OverLimit {
        key: String,
        max: u32,
        per: Option<Duration>,
        count: usize,
    },
}

pub(super) fn reserve_launch_seats_in(
    host: &Arc<dyn Host>,
    seats: &[LaunchReservationSeat],
    limits: &[LabelLimit],
    exclude_launch: Option<&AgentSessionId>,
) -> Result<ReserveOutcome, LaunchReservationErr> {
    let labeled = collect_labeled_seats(seats);
    if labeled.is_empty() {
        return Ok(ReserveOutcome::Reserved(LaunchReservationGuard::default()));
    }
    check_foreign_pid_ns(host.as_ref(), &labeled)?;
    let lock =
        WorkspaceLock::acquire_with_timeout(&host.queue_lock(), super::admission_lock_wait())?;
    write_labeled_seats_locked(host, &lock, labeled, limits, exclude_launch)
}

pub(super) fn reserve_launch_seats_locked_in(
    host: &Arc<dyn Host>,
    lock: &WorkspaceLock,
    seats: &[LaunchReservationSeat],
    limits: &[LabelLimit],
    exclude_launch: Option<&AgentSessionId>,
) -> Result<ReserveOutcome, LaunchReservationErr> {
    let labeled = collect_labeled_seats(seats);
    if labeled.is_empty() {
        return Ok(ReserveOutcome::Reserved(LaunchReservationGuard::default()));
    }
    check_foreign_pid_ns(host.as_ref(), &labeled)?;
    write_labeled_seats_locked(host, lock, labeled, limits, exclude_launch)
}

pub fn label_census(exclude_launch: Option<&AgentSessionId>) -> LabelCensus {
    label_census_in(&SystemHost, exclude_launch)
}

pub(super) fn label_census_in(
    host: &dyn Host,
    exclude_launch: Option<&AgentSessionId>,
) -> LabelCensus {
    let live_reservations = read_live_reservations(host);

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut seen_rows: HashSet<(WorkspaceId, AgentSessionId)> = HashSet::new();
    let mut unreadable_rooms: HashSet<WorkspaceId> = HashSet::new();

    let workspaces = match host.workspaces() {
        Ok(workspaces) => workspaces,
        Err(err) => {
            tracing::warn!(error = %err, "skipping workspaces in label census");
            Vec::new()
        }
    };

    for workspace in workspaces {
        let agents = match host.agents(&workspace) {
            Ok(agents) => agents,
            Err(err) => {
                tracing::warn!(
                    workspace = %workspace,
                    error = %err,
                    "skipping unreadable workspace in label census"
                );
                unreadable_rooms.insert(workspace);
                continue;
            }
        };
        for agent in &agents {
            for id in agent.identity_ids() {
                seen_rows.insert((workspace.clone(), id.clone()));
            }
            if exclude_launch.is_some_and(|excluded| agent.launch_key() == excluded) {
                continue;
            }
            if !super::open(agent) {
                continue;
            }
            increment_labels(&mut counts, &agent.labels);
        }
    }

    let mut unmatched_by_room: BTreeMap<WorkspaceId, Vec<LaunchReservationRecord>> =
        BTreeMap::new();
    for record in live_reservations {
        if seen_rows.contains(&(record.workspace_id.clone(), record.seat_id.clone())) {
            continue;
        }
        unmatched_by_room
            .entry(record.workspace_id.clone())
            .or_default()
            .push(record);
    }

    for (workspace_id, records) in unmatched_by_room {
        let audit_rows = if unreadable_rooms.contains(&workspace_id) {
            Vec::new()
        } else {
            let seat_ids: HashSet<AgentSessionId> = records
                .iter()
                .map(|record| record.seat_id.clone())
                .collect();
            match host.audit_agents(&workspace_id, &seat_ids) {
                Ok(rows) => rows,
                Err(err) => {
                    tracing::debug!(
                        workspace = %workspace_id,
                        error = %err,
                        "skipping unreadable workspace audit check in label census"
                    );
                    Vec::new()
                }
            }
        };
        for record in records {
            if reservation_suppressed_by_audit(&record, &audit_rows, exclude_launch) {
                continue;
            }
            increment_labels(&mut counts, &record.labels);
        }
    }

    LabelCensus { counts }
}

pub(super) fn read_live_reservations(host: &dyn Host) -> Vec<LaunchReservationRecord> {
    let dir = host.launch_reservations_dir();
    let paths = match reservation_json_paths(&dir) {
        Ok(paths) => paths,
        Err(err) => {
            tracing::warn!(
                path = %dir.display(),
                error = %err,
                "skipping unreadable launch reservations directory"
            );
            return Vec::new();
        }
    };

    let mut live = Vec::new();
    for path in paths {
        let record = match read_reservation_file(&path) {
            ReservationRead::Valid(record) => record,
            ReservationRead::Missing => continue,
            ReservationRead::Corrupt(reason) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %reason,
                    "ignoring corrupt launch reservation"
                );
                continue;
            }
            ReservationRead::NewerVersion(version) => {
                tracing::warn!(
                    path = %path.display(),
                    version,
                    "ignoring newer-version launch reservation"
                );
                continue;
            }
            ReservationRead::Io(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "ignoring unreadable launch reservation"
                );
                continue;
            }
        };
        if host.owner_liveness(&record.owner) == ProcessLiveness::Dead {
            continue;
        }
        live.push(record);
    }
    live
}

fn reservation_suppressed_by_audit(
    record: &LaunchReservationRecord,
    audit_rows: &[AgentState],
    exclude_launch: Option<&AgentSessionId>,
) -> bool {
    let mut matched = audit_rows
        .iter()
        .filter(|agent| agent.identity_ids().any(|id| id == &record.seat_id))
        .peekable();
    if matched.peek().is_none() {
        return false;
    }
    !matched.any(|agent| {
        !exclude_launch.is_some_and(|excluded| agent.launch_key() == excluded) && super::open(agent)
    })
}

fn check_limits_locked(
    host: &dyn Host,
    labeled: &[(AgentSessionId, WorkspaceId, Vec<String>)],
    limits: &[LabelLimit],
    exclude_launch: Option<&AgentSessionId>,
) -> Option<(String, u32, Option<Duration>, usize)> {
    if limits.is_empty() {
        return None;
    }
    let mut launch_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, _, labels) in labeled {
        for label in labels {
            *launch_counts.entry(label.as_str()).or_insert(0) += 1;
        }
    }
    let has_concurrent = limits.iter().any(|limit| limit.per.is_none());
    let has_windowed = limits.iter().any(|limit| limit.per.is_some());
    let census = has_concurrent.then(|| label_census_in(host, exclude_launch));
    let windowed =
        has_windowed.then(|| (host.now_ms(), super::launch_starts::launch_starts_in(host)));
    for limit in limits {
        let count = match limit.per {
            None => census.as_ref().map_or(0, |census| census.count(&limit.key)),
            Some(window) => windowed.as_ref().map_or(0, |(now_ms, starts)| {
                starts.count(&limit.key, window, *now_ms)
            }),
        };
        let needed = launch_counts.get(limit.key.as_str()).copied().unwrap_or(0);
        let total = u64::try_from(count)
            .unwrap_or(u64::MAX)
            .saturating_add(u64::try_from(needed).unwrap_or(u64::MAX));
        if total > u64::from(limit.max) {
            return Some((limit.key.clone(), limit.max, limit.per, count));
        }
    }
    None
}

fn write_labeled_seats_locked(
    host: &Arc<dyn Host>,
    _lock: &WorkspaceLock,
    labeled: Vec<(AgentSessionId, WorkspaceId, Vec<String>)>,
    limits: &[LabelLimit],
    exclude_launch: Option<&AgentSessionId>,
) -> Result<ReserveOutcome, LaunchReservationErr> {
    let dir = host.launch_reservations_dir();
    sweep_reservations(host.as_ref(), &dir)?;
    if let Some((key, max, per, count)) =
        check_limits_locked(host.as_ref(), &labeled, limits, exclude_launch)
    {
        return Ok(ReserveOutcome::OverLimit {
            key,
            max,
            per,
            count,
        });
    }
    atomic::create_dir_all_mode(&dir, DIR_MODE).map_err(LaunchReservationErr::Write)?;
    let owner = host.owner();
    let created_ms = host.now_ms();
    let mut written = RollbackEntries::new(labeled.len());
    for (seat_id, workspace_id, labels) in labeled {
        let record = LaunchReservationRecord {
            version: LAUNCH_RESERVATION_VERSION,
            seat_id: seat_id.clone(),
            workspace_id,
            owner: owner.clone(),
            labels: labels.clone(),
            created_ms,
        };
        let mut bytes = serde_json::to_vec_pretty(&record)
            .map_err(AtomicErr::Json)
            .map_err(LaunchReservationErr::Write)?;
        bytes.push(b'\n');
        let path = reservation_path(&dir, &seat_id);
        written.push(ReservedEntry {
            path: path.clone(),
            seat_id,
            labels,
        });
        atomic::write_bytes_atomically(&path, &bytes).map_err(LaunchReservationErr::Write)?;
    }
    Ok(ReserveOutcome::Reserved(LaunchReservationGuard::new(
        Arc::clone(host),
        written.into_entries(),
    )))
}

fn collect_labeled_seats(
    seats: &[LaunchReservationSeat],
) -> Vec<(AgentSessionId, WorkspaceId, Vec<String>)> {
    let mut out = Vec::new();
    for seat in seats {
        let labels = normalized_labels(&seat.labels);
        if labels.is_empty() {
            continue;
        }
        out.push((seat.seat_id.clone(), seat.workspace_id.clone(), labels));
    }
    out
}

fn check_foreign_pid_ns(
    host: &dyn Host,
    labeled: &[(AgentSessionId, WorkspaceId, Vec<String>)],
) -> Result<(), LaunchReservationErr> {
    let mut checked = HashSet::new();
    for (_, workspace_id, _) in labeled {
        if checked.insert(workspace_id) && host.is_foreign_pid_ns(workspace_id) {
            return Err(LaunchReservationErr::ForeignPidNamespace);
        }
    }
    Ok(())
}

fn sweep_reservations(host: &dyn Host, dir: &Path) -> Result<(), LaunchReservationErr> {
    let paths = reservation_json_paths(dir).map_err(|source| LaunchReservationErr::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for path in paths {
        match read_reservation_file(&path) {
            ReservationRead::Valid(record) => {
                if host.owner_liveness(&record.owner) == ProcessLiveness::Dead {
                    remove_launch_reservation(&path);
                }
            }
            ReservationRead::Corrupt(reason) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %reason,
                    "removing corrupt launch reservation"
                );
                remove_launch_reservation(&path);
            }
            ReservationRead::NewerVersion(version) => {
                tracing::warn!(
                    path = %path.display(),
                    version,
                    "preserving newer-version launch reservation"
                );
            }
            ReservationRead::Io(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "skipping unreadable launch reservation"
                );
            }
            ReservationRead::Missing => {}
        }
    }
    Ok(())
}

fn reservation_json_paths(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry?;
        let is_json = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.ends_with(".json"));
        if is_json {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn read_reservation_file(path: &Path) -> ReservationRead {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return ReservationRead::Missing,
        Err(err) => return ReservationRead::Io(err),
    };
    match serde_json::from_slice::<LaunchReservationRecord>(&bytes) {
        Ok(record) => {
            if record.version > LAUNCH_RESERVATION_VERSION {
                return ReservationRead::NewerVersion(record.version);
            }
            if record.version != LAUNCH_RESERVATION_VERSION {
                return ReservationRead::Corrupt(format!("unsupported version {}", record.version));
            }
            if WorkspaceId::parse(record.workspace_id.as_str()).is_err() {
                return ReservationRead::Corrupt(format!(
                    "invalid workspace id `{}`",
                    record.workspace_id
                ));
            }
            ReservationRead::Valid(record)
        }
        Err(err) => match serde_json::from_slice::<VersionHeader>(&bytes) {
            Ok(header) if header.version > LAUNCH_RESERVATION_VERSION => {
                ReservationRead::NewerVersion(header.version)
            }
            _ => ReservationRead::Corrupt(err.to_string()),
        },
    }
}

fn normalized_labels(labels: &[String]) -> Vec<String> {
    let mut sorted = labels.to_vec();
    sorted.sort();
    sorted.dedup();
    sorted
}

fn reservation_path(dir: &Path, seat_id: &AgentSessionId) -> PathBuf {
    dir.join(format!("{seat_id}.json"))
}

fn increment_labels<'a>(
    counts: &mut BTreeMap<String, usize>,
    labels: impl IntoIterator<Item = &'a String>,
) {
    let unique: BTreeSet<&str> = labels.into_iter().map(String::as_str).collect();
    for label in unique {
        *counts.entry(label.to_owned()).or_insert(0) += 1;
    }
}

fn remove_launch_reservation(path: &Path) {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "failed to remove launch reservation"
        );
    }
}

#[cfg(test)]
mod tests;
