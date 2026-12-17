use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::disk::atomic::{self, AtomicErr};
use crate::disk::lock::WorkspaceLock;
use crate::ids::AgentSessionId;

use super::launch_reservations::{
    LaunchReservationErr, ReservedEntry, VersionHeader, read_live_reservations,
};
use super::{Host, SystemHost, duration_ms};

const LAUNCH_START_VERSION: u32 = 1;
const DIR_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;
const COMPACT_MIN_BYTES: u64 = 512 * 1024;
const COMPACT_SLACK: Duration = Duration::from_secs(3_600);

pub const LAUNCH_START_RETENTION: Duration = Duration::from_secs(30 * 86_400);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct LaunchStartRecord {
    version: u32,
    seat_id: AgentSessionId,
    started_ms: u64,
    labels: Vec<String>,
}

enum DecodedLine {
    Current(LaunchStartRecord),
    NewerVersion,
    Malformed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct LabelStarts {
    pending: Vec<AgentSessionId>,
    started: Vec<(AgentSessionId, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchStarts {
    by_label: BTreeMap<String, LabelStarts>,
}

impl LaunchStarts {
    #[cfg(test)]
    pub(crate) fn from_entries(
        pending: &[(&str, AgentSessionId)],
        started: &[(&str, AgentSessionId, u64)],
    ) -> Self {
        let mut by_label: BTreeMap<String, LabelStarts> = BTreeMap::new();
        for (label, seat_id) in pending {
            by_label
                .entry((*label).to_owned())
                .or_default()
                .pending
                .push(seat_id.clone());
        }
        for (label, seat_id, started_ms) in started {
            by_label
                .entry((*label).to_owned())
                .or_default()
                .started
                .push((seat_id.clone(), *started_ms));
        }
        Self { by_label }
    }

    pub fn count(&self, label: &str, window: Duration, now_ms: u64) -> usize {
        let Some(entries) = self.by_label.get(label) else {
            return 0;
        };
        let window_ms = duration_ms(window);
        let mut started_ids: HashSet<&AgentSessionId> = HashSet::new();
        let mut seen: HashSet<&AgentSessionId> = HashSet::new();
        for (seat_id, started_ms) in &entries.started {
            started_ids.insert(seat_id);
            if started_ms.saturating_add(window_ms) > now_ms {
                seen.insert(seat_id);
            }
        }
        for seat_id in &entries.pending {
            if !started_ids.contains(seat_id) {
                seen.insert(seat_id);
            }
        }
        seen.len()
    }
}

pub fn launch_starts() -> LaunchStarts {
    launch_starts_in(&SystemHost)
}

pub(super) fn launch_starts_in(host: &dyn Host) -> LaunchStarts {
    let live = read_live_reservations(host);
    let path = host.launch_starts_path();
    let records = read_start_records(&path);

    let mut by_label: BTreeMap<String, LabelStarts> = BTreeMap::new();
    for reservation in live {
        for label in reservation.labels {
            by_label
                .entry(label)
                .or_default()
                .pending
                .push(reservation.seat_id.clone());
        }
    }
    for record in records {
        for label in record.labels {
            by_label
                .entry(label)
                .or_default()
                .started
                .push((record.seat_id.clone(), record.started_ms));
        }
    }
    LaunchStarts { by_label }
}

pub(super) fn append_starts_in(
    host: &dyn Host,
    entries: &[ReservedEntry],
) -> Result<(), LaunchReservationErr> {
    if entries.is_empty() {
        return Ok(());
    }
    let path = host.launch_starts_path();
    let lock_path = host.launch_starts_lock();
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        atomic::create_dir_all_mode(parent, DIR_MODE).map_err(LaunchReservationErr::WriteStart)?;
    }
    let _lock = WorkspaceLock::acquire(&lock_path)?;
    let now_ms = host.now_ms();
    let existing_len = match std::fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => 0,
        Err(source) => {
            return Err(LaunchReservationErr::WriteStart(AtomicErr::Io {
                path,
                source,
            }));
        }
    };
    let mut bytes = Vec::new();
    if existing_len > 0 {
        bytes.push(b'\n');
    }
    for entry in entries {
        let record = LaunchStartRecord {
            version: LAUNCH_START_VERSION,
            seat_id: entry.seat_id.clone(),
            started_ms: now_ms,
            labels: entry.labels.clone(),
        };
        serde_json::to_writer(&mut bytes, &record)
            .map_err(AtomicErr::Json)
            .map_err(LaunchReservationErr::WriteStart)?;
        bytes.push(b'\n');
    }
    atomic::append_record_bytes_mode(&path, &bytes, FILE_MODE)
        .map_err(LaunchReservationErr::WriteStart)?;
    atomic::sync_file_data(&path).map_err(LaunchReservationErr::WriteStart)?;
    let new_len = existing_len.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    if let Err(err) = maybe_compact_locked(&path, now_ms, new_len) {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "failed to compact launch start record after durable append"
        );
    }
    Ok(())
}

fn maybe_compact_locked(path: &Path, now_ms: u64, file_len: u64) -> Result<(), AtomicErr> {
    if file_len <= COMPACT_MIN_BYTES {
        return Ok(());
    }
    let retention_ms = duration_ms(LAUNCH_START_RETENTION);
    let trigger_age_ms = retention_ms.saturating_add(duration_ms(COMPACT_SLACK));
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(AtomicErr::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let mut reader = io::BufReader::new(file);
    let mut line = Vec::new();
    let mut first_started_ms = None;
    let mut kept = Vec::new();
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|source| AtomicErr::Io {
                path: path.to_path_buf(),
                source,
            })?;
        if read == 0 {
            break;
        }
        let Some(body) = line.strip_suffix(b"\n") else {
            break;
        };
        if body.is_empty() {
            continue;
        }
        match decode_start_line(body) {
            DecodedLine::Current(record) => {
                if first_started_ms.is_none() {
                    first_started_ms = Some(record.started_ms);
                    if record.started_ms.saturating_add(trigger_age_ms) > now_ms {
                        return Ok(());
                    }
                }
                if record.started_ms.saturating_add(retention_ms) > now_ms {
                    kept.extend_from_slice(body);
                    kept.push(b'\n');
                }
            }
            DecodedLine::NewerVersion => {
                kept.extend_from_slice(body);
                kept.push(b'\n');
            }
            DecodedLine::Malformed => {}
        }
    }
    if first_started_ms.is_none() {
        return Ok(());
    }
    atomic::write_bytes_atomically_mode(path, &kept, FILE_MODE)
}

fn read_start_records(path: &Path) -> Vec<LaunchStartRecord> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "skipping unreadable launch start record"
            );
            return Vec::new();
        }
    };
    let mut records = Vec::new();
    let mut reader = io::BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {
                let Some(body) = line.strip_suffix(b"\n") else {
                    break;
                };
                if body.is_empty() {
                    continue;
                }
                if let DecodedLine::Current(record) = decode_start_line(body) {
                    records.push(record);
                }
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "stopping read of unreadable launch start record"
                );
                break;
            }
        }
    }
    records
}

fn decode_start_line(body: &[u8]) -> DecodedLine {
    match serde_json::from_slice::<LaunchStartRecord>(body) {
        Ok(record) if record.version == LAUNCH_START_VERSION => DecodedLine::Current(record),
        Ok(record) if record.version > LAUNCH_START_VERSION => DecodedLine::NewerVersion,
        Ok(_) => DecodedLine::Malformed,
        Err(_) => match serde_json::from_slice::<VersionHeader>(body) {
            Ok(header) if header.version > LAUNCH_START_VERSION => DecodedLine::NewerVersion,
            _ => DecodedLine::Malformed,
        },
    }
}

#[cfg(test)]
mod tests;
