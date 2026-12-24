use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::disk::atomic::write_temp_then_rename;
use crate::disk::lock::WorkspaceLock;
use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, AgentSessionId, MessageId};

#[derive(Debug, thiserror::Error)]
pub enum CallStoreErr {
    #[error(transparent)]
    Atomic(#[from] crate::disk::atomic::AtomicErr),
    #[error(transparent)]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("json parse error on {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

type Result<T> = std::result::Result<T, CallStoreErr>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seat {
    pub kind: AgentKind,
    pub launch_id: AgentSessionId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HandedAnswer {
    pub value: Value,
    pub at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CallRecord {
    pub launch_id: AgentSessionId,
    pub seats: Vec<Seat>,
    pub stay: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_booked_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_type: Option<String>,
    pub created_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<HandedAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_out_at: Option<Timestamp>,
}

impl CallRecord {
    pub fn owes_answer(&self) -> bool {
        !self.stay
            && self.answer_type.is_some()
            && self.answer.is_none()
            && self.timed_out_at.is_none()
    }
}

pub(super) fn call_path(paths: &StatePaths, launch_id: &AgentSessionId) -> PathBuf {
    paths.calls_dir.join(format!("{launch_id}.json"))
}

pub fn create(paths: &StatePaths, record: &CallRecord) -> Result<()> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    crate::disk::atomic::create_dir_all_mode(&paths.calls_dir, 0o700)?;
    write(&call_path(paths, &record.launch_id), record, None)
}

pub fn load(paths: &StatePaths, launch_id: &AgentSessionId) -> Result<Option<CallRecord>> {
    Ok(read(&call_path(paths, launch_id))?.map(|disk| disk.record))
}

pub(crate) fn list(paths: &StatePaths) -> Result<Vec<CallRecord>> {
    let dir = paths.calls_dir.clone();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(CallStoreErr::Io { path: dir, source }),
    };
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| CallStoreErr::Io {
            path: dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        match read(&path) {
            Ok(disk) => records.extend(disk.map(|disk| disk.record)),
            Err(error) => tracing::warn!(%error, "skipping an unreadable call record"),
        }
    }
    Ok(records)
}

pub fn update<T>(
    paths: &StatePaths,
    launch_id: &AgentSessionId,
    change: impl FnOnce(&mut CallRecord) -> Option<T>,
) -> Result<Option<(CallRecord, T)>> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let path = call_path(paths, launch_id);
    let Some(mut disk) = read(&path)? else {
        return Ok(None);
    };
    let Some(changed) = change(&mut disk.record) else {
        return Ok(None);
    };
    write(&path, &disk.record, disk.schema.as_ref())?;
    Ok(Some((disk.record, changed)))
}

#[derive(Deserialize)]
struct DiskRead {
    #[serde(flatten)]
    record: CallRecord,
    #[serde(default)]
    schema: Option<serde_json::Map<String, Value>>,
}

fn write(
    path: &Path,
    record: &CallRecord,
    retired_schema: Option<&serde_json::Map<String, Value>>,
) -> Result<()> {
    #[derive(Serialize)]
    struct DiskWrite<'a> {
        #[serde(flatten)]
        record: &'a CallRecord,
        #[serde(skip_serializing_if = "Option::is_none")]
        schema: Option<&'a serde_json::Map<String, Value>>,
    }
    let empty = serde_json::Map::new();
    let schema = retired_schema.or_else(|| record.answer_type.as_ref().map(|_| &empty));
    write_temp_then_rename(path, &DiskWrite { record, schema })?;
    Ok(())
}

fn read(path: &Path) -> Result<Option<DiskRead>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(CallStoreErr::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| CallStoreErr::Json {
            path: path.to_path_buf(),
            source,
        })
}
