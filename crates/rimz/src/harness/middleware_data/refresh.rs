use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::Result;
use jiff::Timestamp;
use serde_json::Value;

use super::{RECORD_VERSION, Record, read_in, record_path};
use crate::RuntimePaths;
use crate::config::MiddlewareDataSource;
use crate::disk::lock::{LOCK_TIMEOUT, WorkspaceLock};
use crate::harness::schedule::fire::LoopRunHost;
use crate::proc::OutputLimits;

const LIMITS: OutputLimits = OutputLimits {
    stdout: 256 * 1024,
    stderr_tail: 4 * 1024,
};
const ERROR_MAX_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Refreshed,
    NotDue {
        age_ms: Option<u64>,
        next_due: Timestamp,
    },
    Busy,
    Failed {
        error: String,
    },
}

pub fn run(name: &str, source: &MiddlewareDataSource, force: bool) -> Result<Outcome> {
    run_in(
        &crate::disk::paths::middleware_data_dir(),
        name,
        source,
        force,
    )
}

pub(super) fn run_in(
    dir: &Path,
    name: &str,
    source: &MiddlewareDataSource,
    force: bool,
) -> Result<Outcome> {
    if let Some(outcome) = not_due(dir, name, source, force) {
        return Ok(outcome);
    }
    let lock_path = dir.join(format!("{name}.lock"));
    let _lock = if force {
        WorkspaceLock::acquire_with_timeout(&lock_path, source.timeout + LOCK_TIMEOUT)?
    } else {
        match WorkspaceLock::try_acquire(&lock_path)? {
            Some(lock) => lock,
            None => return Ok(Outcome::Busy),
        }
    };
    if let Some(outcome) = not_due(dir, name, source, force) {
        return Ok(outcome);
    }
    let started = Timestamp::now();
    let prior = read_in(dir, name, source, started);
    let fetched = fetch(source);
    let ended = Timestamp::now();
    let record = match fetched {
        Ok(value) => Record {
            v: RECORD_VERSION,
            command: source.command.clone(),
            value,
            read_at: Some(started),
            last_attempt_at: ended,
            error: None,
        },
        Err(error) => Record {
            v: RECORD_VERSION,
            command: source.command.clone(),
            value: prior.value.unwrap_or_default(),
            read_at: prior.read_at,
            last_attempt_at: ended,
            error: Some(error),
        },
    };
    crate::disk::atomic::write_temp_then_rename_cache(&record_path(dir, name), &record)?;
    Ok(match record.error {
        None => Outcome::Refreshed,
        Some(error) => Outcome::Failed { error },
    })
}

pub fn start_due(
    sources: &BTreeMap<String, MiddlewareDataSource>,
    now: Timestamp,
    host: LoopRunHost,
) -> std::io::Result<()> {
    super::start_if_due(
        &crate::disk::paths::middleware_data_dir(),
        sources,
        now,
        || {
            let runtime = RuntimePaths::shared();
            runtime
                .ensure_shared_dirs()
                .map_err(std::io::Error::other)?;
            crate::harness::schedule::fire::spawn_on_host(
                &runtime,
                &super::REFRESH_ARGS.map(OsString::from),
                "middleware refresh",
                "middleware-data",
                host,
            )
        },
    )
}

fn not_due(dir: &Path, name: &str, source: &MiddlewareDataSource, force: bool) -> Option<Outcome> {
    if force {
        return None;
    }
    let now = Timestamp::now();
    let read = read_in(dir, name, source, now);
    if read.is_due(source, now) {
        return None;
    }
    let next_due = read.last_attempt_at?.checked_add(source.every).ok()?;
    Some(Outcome::NotDue {
        age_ms: read.age_ms,
        next_due,
    })
}

fn fetch(source: &MiddlewareDataSource) -> Result<Value, String> {
    let Some((program, args)) = source.command.split_first() else {
        return Err("command is empty".to_owned());
    };
    let mut command = crate::child_process::command(program);
    command.args(args).current_dir(working_dir());
    crate::harness::check_run::drop_room_identity(&mut command);
    command
        .env_remove(crate::workspace::ENV_WORKSPACE_ID)
        .env_remove(crate::workspace::ENV_PROJECT_ROOT);
    let output = crate::proc::run_limited_output(&mut command, source.timeout, LIMITS)
        .map_err(|error| error_line(&format!("could not run `{program}`: {error}"), &[]))?;
    let reason = if output.timed_out {
        format!(
            "timed out after {}",
            crate::utils::time::format_duration_compact(source.timeout)
        )
    } else if output.stdout_over_limit {
        format!("output exceeded {} KiB", LIMITS.stdout / 1024)
    } else if let Some(code) = output.status.code().filter(|code| *code != 0) {
        format!("exited with status {code}")
    } else if !output.status.success() {
        format!("killed by {}", output.status)
    } else {
        return serde_json::from_slice(&output.stdout).map_err(|error| {
            error_line(
                &format!("output is not one JSON value: {error}"),
                &output.stderr,
            )
        });
    };
    Err(error_line(&reason, &output.stderr))
}

fn working_dir() -> PathBuf {
    crate::utils::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map_or_else(crate::disk::paths::rimz_home, PathBuf::from)
}

fn error_line(reason: &str, stderr: &[u8]) -> String {
    let reason = crate::packs::one_line(&reason.split_whitespace().collect::<Vec<_>>().join(" "));
    let stderr = crate::packs::one_line(
        &String::from_utf8_lossy(stderr)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    );
    let mut line = if stderr.is_empty() {
        reason
    } else {
        let budget = ERROR_MAX_BYTES.saturating_sub(reason.len() + "; stderr: ".len());
        let start = stderr.ceil_char_boundary(stderr.len().saturating_sub(budget));
        format!("{reason}; stderr: {}", &stderr[start..])
    };
    line.truncate(line.floor_char_boundary(ERROR_MAX_BYTES));
    line
}
