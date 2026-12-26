use super::{LspErr, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct LaunchId(String);

#[cfg(test)]
impl From<String> for LaunchId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Lease {
    pub launch_id: Option<LaunchId>,
    pub pid: u32,
    pub start_token: String,
    pub since_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Starting,
    Indexing,
    Ready,
    Dormant {
        since_ms: u64,
        reason: Option<StopReason>,
    },
    Stopped {
        reason: StopReason,
        at_ms: u64,
    },
}

impl State {
    pub fn is_running(&self) -> bool {
        matches!(self, State::Starting | State::Indexing | State::Ready)
    }

    pub fn is_alarm(&self) -> bool {
        matches!(
            self,
            State::Dormant {
                reason: Some(StopReason::Crashed | StopReason::MemoryPressure),
                ..
            }
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, thiserror::Error)]
pub enum StopReason {
    #[serde(rename = "released")]
    #[error("released")]
    Released,
    #[serde(rename = "checkout removed")]
    #[error("checkout removed")]
    CheckoutRemoved,
    #[serde(rename = "memory pressure")]
    #[error("memory pressure")]
    MemoryPressure,
    #[serde(rename = "crashed")]
    #[error("crashed")]
    Crashed,
    #[serde(rename = "stopped by hand")]
    #[error("stopped by hand")]
    StoppedByHand,
    #[serde(rename = "never leased")]
    #[error("never leased")]
    NeverLeased,
    #[serde(rename = "idle")]
    #[error("idle")]
    Idle,
    #[serde(rename = "recycled")]
    #[error("recycled")]
    Recycled,
    #[serde(rename = "evicted")]
    #[error("evicted")]
    Evicted,
    #[serde(rename = "team done")]
    #[error("team done")]
    TeamDone,
    #[serde(rename = "untrusted")]
    #[error("untrusted")]
    Untrusted,
}

impl StopReason {
    pub(super) fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::CheckoutRemoved | Self::Released | Self::NeverLeased
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AttachedEditor {
    pub pid: u32,
    pub name: Option<String>,
    pub since_ms: u64,
    pub open: Vec<OpenDocument>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct OpenDocument {
    pub uri: String,
    pub owner: bool,
    #[serde(default)]
    pub dirty: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CrashCause {
    pub at_ms: u64,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stderr_tail: String,
    pub error: Option<String>,
}

impl CrashCause {
    pub fn exit_summary(&self) -> String {
        if let Some(code) = self.exit_code {
            return format!("exit code {code}");
        }
        if let Some(signal) = self.signal {
            return format!("signal {signal}");
        }
        self.error.clone().unwrap_or_else(|| "unknown cause".into())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Entry {
    #[serde(default)]
    pub kind: Option<crate::config::LspServerKind>,
    #[serde(default)]
    pub editor_check_on_save: Option<bool>,
    pub root: PathBuf,
    pub project: Option<PathBuf>,
    pub server: String,
    pub nonce: String,
    pub broker_pid: u32,
    pub broker_start_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker_build_id: Option<String>,
    pub server_pid: Option<u32>,
    pub server_start_token: Option<String>,
    pub state: State,
    pub started_at_ms: u64,
    pub ready_at_ms: Option<u64>,
    pub estimate_bytes: u64,
    pub settings_hash: String,
    pub request_count: u64,
    pub last_request_at_ms: Option<u64>,
    pub peak_rss_kb: u64,
    #[serde(default)]
    pub restarts: u64,
    #[serde(default)]
    pub last_crash: Option<CrashCause>,
    pub leases: Vec<Lease>,
    #[serde(default)]
    pub attached: Vec<AttachedEditor>,
}

impl Entry {
    pub(super) fn broker_liveness(&self) -> crate::proc::ProcessLiveness {
        crate::proc::process_liveness(self.broker_pid, Some(&self.broker_start_token))
    }

    pub(super) fn broker_is_alive(&self) -> bool {
        self.broker_liveness() == crate::proc::ProcessLiveness::Live
    }

    pub(super) fn has_live_lease_holder(&self) -> bool {
        let foreign_observer = crate::workspace::record::project_root_is_foreign_pid_ns(
            self.project.as_deref().unwrap_or(&self.root),
        );
        self.leases.iter().any(|lease| {
            let liveness = crate::proc::process_liveness(lease.pid, Some(&lease.start_token));
            if foreign_observer {
                liveness != crate::proc::ProcessLiveness::Dead
            } else {
                liveness == crate::proc::ProcessLiveness::Live
            }
        })
    }
}

pub fn key(root: &Path, server: &str) -> Result<String> {
    if server.is_empty()
        || !server
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(LspErr::Configuration(
            "server names must contain only letters, numbers, - or _".into(),
        ));
    }
    let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
    Ok(format!("{}-{server}", hex::encode(&digest[..8])))
}

pub fn enclosing_checkout<'a>(cwd: &Path, entries: &'a [Entry]) -> Option<&'a Path> {
    entries
        .iter()
        .filter(|entry| cwd.starts_with(&entry.root))
        .max_by_key(|entry| entry.root.components().count())
        .map(|entry| entry.root.as_path())
}

pub(super) fn kill_order(entries: &mut [Entry]) {
    entries.sort_by(|left, right| {
        let rank = |entry: &Entry| {
            (
                entry.last_request_at_ms.unwrap_or(entry.started_at_ms),
                entry.started_at_ms,
            )
        };
        rank(left)
            .cmp(&rank(right))
            .then_with(|| left.root.cmp(&right.root))
            .then_with(|| left.server.cmp(&right.server))
    });
}

pub fn directory(root: &Path, server: &str) -> Result<PathBuf> {
    directory_at(&crate::disk::paths::lsp_runtime_dir(), root, server)
}

fn directory_at(base: &Path, root: &Path, server: &str) -> Result<PathBuf> {
    let directory = base.join(key(root, server)?);
    crate::sock::validate_socket_path(&directory.join("sock"))?;
    Ok(directory)
}

pub(super) fn lock() -> Result<crate::disk::lock::WorkspaceLock> {
    lock_with_probe(
        || {
            ensure_runtime()?;
            Ok(crate::disk::lock::WorkspaceLock::acquire(
                &crate::disk::paths::lsp_runtime_dir().join("admission.lock"),
            )?)
        },
        socket_denied,
    )
}

fn lock_with_probe(
    acquire: impl FnOnce() -> Result<crate::disk::lock::WorkspaceLock>,
    probe: impl FnOnce() -> bool,
) -> Result<crate::disk::lock::WorkspaceLock> {
    acquire().map_err(|error| {
        if probe() {
            LspErr::CommandSandbox
        } else {
            error
        }
    })
}

pub(super) fn socket_denied() -> bool {
    socket_denied_with(|| UnixStream::connect("/dev/null/rimz-lsp-probe"))
}

fn socket_denied_with(connect: impl FnOnce() -> std::io::Result<UnixStream>) -> bool {
    connect()
        .is_err_and(|error| error.raw_os_error() == Some(rustix::io::Errno::PERM.raw_os_error()))
}

pub(super) fn publish(entry: &Entry) -> Result<()> {
    ensure_runtime()?;
    let directory = directory(&entry.root, &entry.server)?;
    publish_at(&directory, entry)
}

fn publish_at(directory: &Path, entry: &Entry) -> Result<()> {
    crate::disk::paths::ensure_private_runtime_dir(directory)?;
    let _lock = crate::disk::lock::WorkspaceLock::acquire(&directory.join("entry.lock"))?;
    let path = directory.join("entry.json");
    crate::disk::atomic::write_temp_then_rename_cache(&path, entry)?;
    Ok(())
}

fn ensure_runtime() -> Result<()> {
    for path in [
        crate::disk::paths::runtime_home(),
        crate::disk::paths::runtime_rimz_root(),
        crate::disk::paths::lsp_runtime_dir(),
    ] {
        crate::disk::paths::ensure_private_runtime_dir(&path)?;
    }
    Ok(())
}

pub fn read_entries() -> Result<Vec<Entry>> {
    read_entries_at(&crate::disk::paths::lsp_runtime_dir())
}

fn read_entries_at(base: &Path) -> Result<Vec<Entry>> {
    let directories = match std::fs::read_dir(base) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut entries = Vec::new();
    for directory in directories {
        let directory = directory?;
        match read_row(&directory) {
            Ok(Some(entry)) => entries.push(entry),
            Ok(None) => {}
            Err(error) => record_unreadable_once(directory.path(), &error),
        }
    }
    Ok(entries)
}

pub(super) fn read_entry(directory: &Path) -> Result<Option<Entry>> {
    let bytes = match std::fs::read(directory.join("entry.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn read_row(directory: &std::fs::DirEntry) -> Result<Option<Entry>> {
    if !directory.file_type()?.is_dir() || directory.file_name() == "queue" {
        return Ok(None);
    }
    let Some(entry) = read_entry(&directory.path())? else {
        return Ok(None);
    };
    if directory.file_name() != std::ffi::OsStr::new(&key(&entry.root, &entry.server)?) {
        return Err(LspErr::Protocol("registry key does not match entry".into()));
    }
    Ok(Some(entry))
}

fn record_unreadable_once(row: PathBuf, error: &LspErr) {
    static RECORDED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let recorded = RECORDED.get_or_init(|| Mutex::new(HashSet::new()));
    let Ok(mut recorded) = recorded.lock() else {
        return;
    };
    if !recorded.insert(row.clone()) {
        return;
    }
    crate::diag::lsp::append(&crate::diag::lsp::Record {
        at: jiff::Timestamp::now(),
        root: row,
        server: String::new(),
        event: "unreadable_entry".into(),
        details: serde_json::json!({"error": error.to_string()}),
    });
}

pub fn request(
    entry: &Entry,
    request: &serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    request_at(
        &crate::disk::paths::lsp_runtime_dir(),
        entry,
        request,
        timeout,
    )
}

fn request_at(
    base: &Path,
    entry: &Entry,
    request: &serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value> {
    let mut stream =
        UnixStream::connect(directory_at(base, &entry.root, &entry.server)?.join("sock"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    serde_json::to_writer(&mut stream, request)?;
    stream.write_all(b"\n")?;
    let mut response = String::new();
    BufReader::new(stream)
        .take(64 * 1024 * 1024)
        .read_line(&mut response)?;
    if !response.ends_with('\n') {
        return Err(LspErr::Protocol("incomplete socket response".into()));
    }
    let response: serde_json::Value = serde_json::from_str(&response)?;
    if response.get("nonce").and_then(serde_json::Value::as_str) != Some(entry.nonce.as_str()) {
        return Err(LspErr::Protocol("broker nonce changed".into()));
    }
    Ok(response)
}

pub(super) fn wait_until(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if ready() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    ready()
}

pub(super) fn is_live(entry: &Entry) -> bool {
    is_live_at(&crate::disk::paths::lsp_runtime_dir(), entry)
}

fn is_live_at(base: &Path, entry: &Entry) -> bool {
    entry.broker_liveness() != crate::proc::ProcessLiveness::Dead
        && request_at(
            base,
            entry,
            &serde_json::json!({"op": "hello"}),
            Duration::from_secs(2),
        )
        .is_ok()
}

pub fn sweep() -> Result<Vec<Entry>> {
    let _lock = lock()?;
    sweep_locked()
}

pub(super) fn sweep_locked() -> Result<Vec<Entry>> {
    sweep_at(&crate::disk::paths::lsp_runtime_dir())
}

fn sweep_at(base: &Path) -> Result<Vec<Entry>> {
    let mut live = Vec::new();
    for entry in read_entries_at(base)? {
        let alive = match entry.broker_liveness() {
            crate::proc::ProcessLiveness::Live => true,
            crate::proc::ProcessLiveness::Dead => false,
            crate::proc::ProcessLiveness::ForeignNamespace => is_live_at(base, &entry),
        };
        if alive {
            live.push(entry);
            continue;
        }
        if entry.has_live_lease_holder() {
            continue;
        }
        match std::fs::remove_dir_all(directory_at(base, &entry.root, &entry.server)?) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        crate::diag::lsp::append(&crate::diag::lsp::Record {
            at: jiff::Timestamp::now(),
            root: entry.root,
            server: entry.server,
            event: "swept".into(),
            details: serde_json::json!({
                "broker_pid": entry.broker_pid,
                "state": entry.state,
                "leases": entry.leases.len(),
                "peak_rss_kb": entry.peak_rss_kb,
                "last_crash": entry.last_crash,
            }),
        });
    }
    Ok(live)
}

#[cfg(feature = "testkit")]
pub mod testkit {
    use super::*;

    pub fn publish(base: &Path, entry: &Entry) -> Result<()> {
        publish_at(&directory_at(base, &entry.root, &entry.server)?, entry)
    }

    pub fn sweep(base: &Path) -> Result<Vec<Entry>> {
        let _lock = crate::disk::lock::WorkspaceLock::acquire(&base.join("admission.lock"))?;
        sweep_at(base)
    }
}

fn live_for_checkout(root: &Path) -> Result<Vec<Entry>> {
    let root = std::fs::canonicalize(root)?;
    Ok(read_entries()?
        .into_iter()
        .filter(|entry| {
            entry.root == root && !matches!(entry.state, State::Stopped { .. }) && is_live(entry)
        })
        .collect())
}

pub(crate) fn live_server_names(root: &Path) -> Result<Vec<String>> {
    Ok(live_for_checkout(root)?
        .into_iter()
        .map(|entry| entry.server)
        .collect())
}

pub(crate) fn stop_checkout(root: &Path, reason: StopReason) -> Result<()> {
    acknowledge_all(
        checkout_entries(root)?,
        &serde_json::json!({"op": "stop", "reason": reason}),
    )
}

pub fn register_lease(root: &Path, launch_id: Option<&str>, pid: u32) -> Result<()> {
    register_lease_at(&crate::disk::paths::lsp_runtime_dir(), root, launch_id, pid)
}

fn register_lease_at(base: &Path, root: &Path, launch_id: Option<&str>, pid: u32) -> Result<()> {
    let start_token = crate::proc::process_start_token(pid)
        .ok_or_else(|| LspErr::Protocol(format!("cannot identify lease process {pid}")))?;
    let root = std::fs::canonicalize(root)?;
    let entries = read_entries_at(base)?
        .into_iter()
        .filter(|entry| entry.root == root && !matches!(entry.state, State::Stopped { .. }));
    acknowledge_all_at(
        base,
        entries,
        &serde_json::json!({"op": "lease", "launch_id": launch_id, "pid": pid, "start_token": start_token}),
    )
}

pub fn release_lease(root: &Path, launch_id: Option<&str>, pid: u32) -> Result<()> {
    acknowledge_all(
        checkout_entries(root)?,
        &serde_json::json!({"op": "release", "launch_id": launch_id, "pid": pid}),
    )
}

fn checkout_entries(root: &Path) -> Result<impl Iterator<Item = Entry>> {
    let root = std::fs::canonicalize(root)
        .unwrap_or_else(|_| crate::utils::path::normalize_path_lexical(root));
    Ok(read_entries()?
        .into_iter()
        .filter(move |entry| entry.root == root))
}

fn acknowledge_all(
    entries: impl IntoIterator<Item = Entry>,
    operation: &serde_json::Value,
) -> Result<()> {
    acknowledge_all_at(&crate::disk::paths::lsp_runtime_dir(), entries, operation)
}

enum ForeignSocket {
    Gone,
    Unknown,
    Present(PathBuf),
}

fn foreign_socket(base: &Path, entry: &Entry) -> ForeignSocket {
    let Ok(directory) = directory_at(base, &entry.root, &entry.server) else {
        return ForeignSocket::Unknown;
    };
    let sock = directory.join("sock");
    if !sock.exists() {
        return ForeignSocket::Gone;
    }
    if read_entry(&directory)
        .ok()
        .flatten()
        .is_some_and(|current| current.nonce != entry.nonce)
    {
        return ForeignSocket::Gone;
    }
    ForeignSocket::Present(sock)
}

pub(super) fn broker_is_gone(entry: &Entry, liveness: crate::proc::ProcessLiveness) -> bool {
    broker_is_gone_at(&crate::disk::paths::lsp_runtime_dir(), entry, liveness)
}

fn broker_is_gone_at(base: &Path, entry: &Entry, liveness: crate::proc::ProcessLiveness) -> bool {
    match liveness {
        crate::proc::ProcessLiveness::Dead => true,
        crate::proc::ProcessLiveness::Live => false,
        crate::proc::ProcessLiveness::ForeignNamespace => match foreign_socket(base, entry) {
            ForeignSocket::Gone => true,
            ForeignSocket::Unknown => false,
            ForeignSocket::Present(sock) => matches!(
                UnixStream::connect(&sock),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                    )
            ),
        },
    }
}

fn acknowledge_all_at(
    base: &Path,
    entries: impl IntoIterator<Item = Entry>,
    operation: &serde_json::Value,
) -> Result<()> {
    let mut first_error = None;
    for entry in entries {
        let liveness = entry.broker_liveness();
        if liveness == crate::proc::ProcessLiveness::Dead
            || (liveness == crate::proc::ProcessLiveness::ForeignNamespace
                && matches!(foreign_socket(base, &entry), ForeignSocket::Gone))
        {
            continue;
        }
        let response =
            request_at(base, &entry, operation, Duration::from_secs(2)).and_then(|response| {
                if response.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
                    Ok(())
                } else {
                    Err(LspErr::Protocol(format!(
                        "{} did not acknowledge {}",
                        entry.server, operation["op"]
                    )))
                }
            });
        if let Err(error) = response {
            if broker_is_gone_at(base, &entry, entry.broker_liveness()) {
                continue;
            }
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests;
