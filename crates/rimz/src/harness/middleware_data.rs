use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::RuntimePaths;
use crate::config::MiddlewareDataSource;

pub mod refresh;

const RECORD_VERSION: u32 = 1;
const CHECK_INTERVAL: SignedDuration = SignedDuration::from_secs(10);
const REFRESH_ARGS: [&str; 2] = ["middleware", "refresh"];

#[derive(Debug, Clone, PartialEq)]
pub struct DataRead {
    pub value: Option<Value>,
    pub read_at: Option<Timestamp>,
    pub age_ms: Option<u64>,
    pub last_attempt_at: Option<Timestamp>,
    pub error: Option<String>,
}

impl DataRead {
    fn is_due(&self, source: &MiddlewareDataSource, now: Timestamp) -> bool {
        self.last_attempt_at.is_none_or(|last| {
            Duration::try_from(now.duration_since(last))
                .map_or(true, |elapsed| elapsed >= source.every)
        })
    }

    fn unread(error: String) -> Self {
        Self {
            value: None,
            read_at: None,
            age_ms: None,
            last_attempt_at: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    v: u32,
    command: Vec<String>,
    #[serde(default)]
    value: Value,
    read_at: Option<Timestamp>,
    last_attempt_at: Timestamp,
    error: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct RefreshMemo {
    last_check: Option<Timestamp>,
}

pub fn read(name: &str, source: &MiddlewareDataSource, now: Timestamp) -> DataRead {
    read_in(
        &crate::disk::paths::middleware_data_dir(),
        name,
        source,
        now,
    )
}

pub(crate) fn refresh_if_due(
    runtime: &RuntimePaths,
    sources: &BTreeMap<String, MiddlewareDataSource>,
    now: Timestamp,
    memo: &mut RefreshMemo,
) {
    spawn_if_due(
        &crate::disk::paths::middleware_data_dir(),
        sources,
        now,
        memo,
        || crate::child_process::spawn_detached_rimz(runtime, REFRESH_ARGS, "middleware-data"),
    );
}

fn spawn_if_due(
    dir: &Path,
    sources: &BTreeMap<String, MiddlewareDataSource>,
    now: Timestamp,
    memo: &mut RefreshMemo,
    spawn: impl FnOnce() -> std::io::Result<()>,
) {
    if sources.is_empty()
        || memo.last_check.is_some_and(|last| {
            (SignedDuration::ZERO..CHECK_INTERVAL).contains(&now.duration_since(last))
        })
    {
        return;
    }
    memo.last_check = Some(now);
    if let Err(error) = start_if_due(dir, sources, now, spawn) {
        tracing::debug!(%error, "middleware data refresh spawn failed; retrying after the check interval");
    }
}

fn start_if_due(
    dir: &Path,
    sources: &BTreeMap<String, MiddlewareDataSource>,
    now: Timestamp,
    start: impl FnOnce() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let due = sources
        .iter()
        .any(|(name, source)| read_in(dir, name, source, now).is_due(source, now));
    if due { start() } else { Ok(()) }
}

fn record_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.json"))
}

fn read_in(dir: &Path, name: &str, source: &MiddlewareDataSource, now: Timestamp) -> DataRead {
    let record = match load(&record_path(dir, name)) {
        Ok(Some(record)) => record,
        Ok(None) => return DataRead::unread("not refreshed yet".to_owned()),
        Err(error) => return DataRead::unread(format!("cache unreadable: {error}")),
    };
    if record.command != source.command {
        return DataRead::unread("command changed since the last refresh".to_owned());
    }
    DataRead {
        value: record.read_at.map(|_| record.value),
        age_ms: record
            .read_at
            .map(|read_at| u64::try_from(now.duration_since(read_at).as_millis()).unwrap_or(0)),
        read_at: record.read_at,
        last_attempt_at: Some(record.last_attempt_at),
        error: record.error,
    }
}

fn load(path: &Path) -> Result<Option<Record>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let record: Record = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if record.v != RECORD_VERSION {
        return Err(format!("unknown record version {}", record.v));
    }
    Ok(Some(record))
}

#[cfg(test)]
mod tests;
