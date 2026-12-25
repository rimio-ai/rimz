use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::disk::atomic;
use crate::disk::lock::{LockErr, SharedAppendLock, WorkspaceLock};
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::ids::{AgentKind, EventId};

use super::event_log::{self, EventLogErr, LogExtent};
use super::snapshot::HookDrainLag;

const CURSOR_VERSION: u32 = 1;

pub(crate) struct DrainerStop {
    _spawn: WorkspaceLock,
    _lifetime: WorkspaceLock,
}

pub(crate) fn stop_drainer(runtime: &RuntimePaths) -> Result<DrainerStop, EventLogErr> {
    use crate::disk::lock::LOCK_TIMEOUT;
    use std::io::Write as _;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    let spawn_lock = runtime.hook_drainer_spawn_lock();
    let spawn = WorkspaceLock::acquire(&spawn_lock).map_err(lock_error(&spawn_lock))?;
    let path = runtime.hook_drainer_lock();
    let started = Instant::now();
    let lifetime = loop {
        if let Some(lock) = WorkspaceLock::try_acquire(&path).map_err(lock_error(&path))? {
            break lock;
        }
        let remaining = LOCK_TIMEOUT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(lock_error(&path)(LockErr::Timeout {
                path: path.clone(),
                waited: started.elapsed(),
            }));
        }
        let socket_path = runtime.hook_drainer_socket_path();
        if let Ok(mut stream) = UnixStream::connect(&socket_path)
            && stream
                .set_write_timeout(Some(Duration::from_millis(200)))
                .is_ok()
        {
            let request = serde_json::json!({"through": 0, "reply_for": null, "stop": true});
            let _ = writeln!(stream, "{request}");
        }
        std::thread::sleep(Duration::from_millis(5).min(remaining));
    };
    Ok(DrainerStop {
        _spawn: spawn,
        _lifetime: lifetime,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookIngress {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    pub schema_version: String,
    pub event_id: EventId,
    pub ts: Timestamp,
    pub source: AgentKind,
    pub event: Option<String>,
    pub payload: String,
    pub cwd: PathBuf,
    pub hook_pid: u32,
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_compact_claim: Option<crate::store::event::SoftCompactClaim>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDrainCursor {
    pub version: u32,
    pub applied: u64,
    pub claimed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_event_id: Option<EventId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_event_id: Option<EventId>,
    pub log_extent_at_claim: LogExtent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_frames: Option<u64>,
}

impl Default for HookDrainCursor {
    fn default() -> Self {
        Self {
            version: CURSOR_VERSION,
            applied: 0,
            claimed: 0,
            applied_event_id: None,
            claimed_event_id: None,
            log_extent_at_claim: LogExtent {
                generation: 0,
                offset: 0,
            },
            applied_frames: None,
        }
    }
}

#[must_use = "durability barrier; check the result"]
pub fn append(
    paths: &StatePaths,
    frame: &HookIngress,
    _lock: &SharedAppendLock,
) -> Result<u64, EventLogErr> {
    event_log::append(&paths.hook_ingress_log, frame)?;
    event_log::log_len(&paths.hook_ingress_log)
}

#[cfg(any(test, feature = "testkit"))]
pub fn read_from_offset(
    paths: &StatePaths,
    start: u64,
) -> Result<(Vec<(HookIngress, u64)>, u64), EventLogErr> {
    let through = {
        let _lock = WorkspaceLock::acquire(&paths.hook_ingress_lock)
            .map_err(lock_error(&paths.hook_ingress_lock))?;
        event_log::log_len(&paths.hook_ingress_log)?
    };
    let mut frames = Vec::new();
    let end = event_log::visit_records_through_offset(
        &paths.hook_ingress_log,
        start,
        through,
        false,
        |frame, end| {
            frames.push((frame, end));
        },
    )?;
    Ok((frames, end))
}

pub(crate) fn repair_and_read(
    paths: &StatePaths,
    start: u64,
    _workspace: &WorkspaceLock,
    wait: std::time::Duration,
    diag: &crate::diag::DiagSink,
) -> Result<Vec<(Option<HookIngress>, u64)>, EventLogErr> {
    use crate::diag::record::DiagEvent;

    let _ingress = WorkspaceLock::acquire_with_timeout(&paths.hook_ingress_lock, wait)
        .map_err(lock_error(&paths.hook_ingress_lock))?;
    let mut records = Vec::new();
    for (at, terminated, bytes) in
        event_log::frame::read_rows(&paths.hook_ingress_log, start, false)?
    {
        let end = at + bytes.len() as u64 + u64::from(terminated);
        if !terminated {
            atomic::truncate_file(&paths.hook_ingress_log, at)?;
            diag.emit(DiagEvent::HookIngressTruncated { start: at, end });
            break;
        }
        match event_log::frame::decode_record(at, &bytes) {
            Ok(frame) => records.push((Some(frame), end)),
            Err(error) if error.is_corruption() => {
                let fused = fused_frame(at, &bytes);
                diag.emit(DiagEvent::HookIngressSkipped {
                    start: at,
                    end: fused.as_ref().map_or(end, |(start, _)| *start),
                    error: error.to_string(),
                });
                records.push((fused.map(|(_, frame)| frame), end));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(records)
}

fn fused_frame(at: u64, row: &[u8]) -> Option<(u64, HookIngress)> {
    (1..row.len())
        .filter(|&start| row[start].is_ascii_digit())
        .find_map(|start| {
            let start_at = at + start as u64;
            let frame = event_log::frame::decode_record(start_at, &row[start..]).ok()?;
            Some((start_at, frame))
        })
}

pub fn read_cursor(paths: &StatePaths) -> Result<HookDrainCursor, EventLogErr> {
    Ok(read_valid_cursor(paths)?.unwrap_or_default())
}

fn read_valid_cursor(paths: &StatePaths) -> Result<Option<HookDrainCursor>, EventLogErr> {
    let path = &paths.hook_drain_cursor;
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(Some(HookDrainCursor::default()));
        }
        Err(source) => return Err(EventLogErr::io(path)(source)),
    };
    let cursor: HookDrainCursor =
        serde_json::from_slice(&bytes).map_err(atomic::AtomicErr::Json)?;
    if cursor.version != CURSOR_VERSION {
        return Err(EventLogErr::io(path)(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported hook drain cursor version {}", cursor.version),
        )));
    }
    let len = event_log::log_len(&paths.hook_ingress_log)?;
    if cursor.applied > len || cursor.claimed > len {
        return Ok(None);
    }
    for (end, expected_id) in [
        (cursor.applied, &cursor.applied_event_id),
        (cursor.claimed, &cursor.claimed_event_id),
    ] {
        if end == 0 {
            if expected_id.is_some() {
                return Ok(None);
            }
            continue;
        }
        let Some((at, bytes)) = event_log::frame::read_row_ending_at(&paths.hook_ingress_log, end)?
        else {
            return Ok(None);
        };
        let id = match event_log::frame::decode_record::<HookIngress>(at, &bytes) {
            Ok(frame) => Some(frame.event_id),
            Err(error) if error.is_corruption() => {
                fused_frame(at, &bytes).map(|(_, frame)| frame.event_id)
            }
            Err(error) => return Err(error),
        };
        if *expected_id != id {
            return Ok(None);
        }
    }
    Ok(Some(cursor))
}

pub(crate) fn has_pending_ingress(paths: &StatePaths) -> Result<bool, EventLogErr> {
    let cursor = read_cursor(paths)?;
    let len = event_log::log_len(&paths.hook_ingress_log)?;
    Ok(len != cursor.applied)
}

pub(crate) fn peek_pending(paths: &StatePaths) -> Result<Vec<HookIngress>, EventLogErr> {
    let _lock = SharedAppendLock::acquire(&paths.hook_ingress_lock)
        .map_err(lock_error(&paths.hook_ingress_lock))?;
    let start = read_cursor(paths)?.applied;
    let through = event_log::log_len(&paths.hook_ingress_log)?;
    let mut frames = Vec::new();
    event_log::visit_records_through_offset(
        &paths.hook_ingress_log,
        start,
        through,
        false,
        |frame, _| frames.push(frame),
    )?;
    Ok(frames)
}

pub(crate) fn drain_lag(paths: &StatePaths) -> Result<Option<HookDrainLag>, EventLogErr> {
    let Some(cursor) = read_valid_cursor(paths)? else {
        return Ok(None);
    };
    let Some(row) =
        event_log::frame::read_row_starting_at(&paths.hook_ingress_log, cursor.applied)?
    else {
        return Ok(None);
    };
    let Ok(frame) = event_log::frame::decode_record::<HookIngress>(cursor.applied, &row) else {
        return Ok(None);
    };
    Ok(Some(HookDrainLag {
        since: frame.ts,
        applied_frames: cursor.applied_frames,
    }))
}

#[must_use = "durability barrier; check the result"]
pub(crate) fn write_cursor(
    paths: &StatePaths,
    cursor: &HookDrainCursor,
    _lock: &WorkspaceLock,
) -> Result<(), EventLogErr> {
    atomic::write_temp_then_rename(&paths.hook_drain_cursor, cursor)?;
    Ok(())
}

#[must_use = "atomicity barrier; check the result"]
pub(crate) fn write_cursor_cache(
    paths: &StatePaths,
    cursor: &HookDrainCursor,
    _lock: &WorkspaceLock,
) -> Result<(), EventLogErr> {
    atomic::write_temp_then_rename_cache(&paths.hook_drain_cursor, cursor)?;
    Ok(())
}

#[must_use = "durability barrier; check the result"]
pub(crate) fn truncate_drained(
    paths: &StatePaths,
    lock: &WorkspaceLock,
) -> Result<bool, EventLogErr> {
    let _ingress = WorkspaceLock::acquire(&paths.hook_ingress_lock)
        .map_err(lock_error(&paths.hook_ingress_lock))?;
    let len = event_log::log_len(&paths.hook_ingress_log)?;
    if len == 0 {
        return Ok(false);
    }
    let cursor = read_cursor(paths)?;
    if cursor.applied != len || cursor.claimed != len {
        return Ok(false);
    }
    atomic::truncate_file(&paths.hook_ingress_log, 0)?;
    let reset = HookDrainCursor {
        applied_frames: Some(0),
        ..HookDrainCursor::default()
    };
    write_cursor_cache(paths, &reset, lock)?;
    Ok(true)
}

fn lock_error(path: &Path) -> impl FnOnce(LockErr) -> EventLogErr + '_ {
    move |error| EventLogErr::io(path)(io::Error::other(error))
}

mod sampler;
#[cfg(test)]
mod tests;

pub use sampler::{admit_sampled, clear_sampled, record_sampled};
