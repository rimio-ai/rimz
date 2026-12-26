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
    let start_token = crate::proc::process_start_token(pid)
        .ok_or_else(|| LspErr::Protocol(format!("cannot identify lease process {pid}")))?;
    acknowledge_all(
        live_for_checkout(root)?,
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

fn acknowledge_all_at(
    base: &Path,
    entries: impl IntoIterator<Item = Entry>,
    operation: &serde_json::Value,
) -> Result<()> {
    let mut first_error = None;
    for entry in entries {
        if entry.broker_liveness() == crate::proc::ProcessLiveness::Dead {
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
            if entry.broker_liveness() == crate::proc::ProcessLiveness::Dead {
                continue;
            }
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_probe_only_classifies_eperm() {
        use rustix::io::Errno;
        for (errno, denied) in [
            (Errno::PERM, true),
            (Errno::NOENT, false),
            (Errno::CONNREFUSED, false),
            (Errno::ACCESS, false),
            (Errno::NOTDIR, false),
        ] {
            assert_eq!(
                socket_denied_with(|| Err(std::io::Error::from_raw_os_error(errno.raw_os_error()))),
                denied,
                "{errno}"
            );
        }
    }

    #[test]
    fn lock_failure_checks_command_sandbox() {
        use crate::disk::lock::LockErr;
        use rustix::io::Errno;
        for denied in [true, false] {
            let error = lock_with_probe(
                || {
                    Err(LockErr::Open {
                        path: "/runtime/admission.lock".into(),
                        source: std::io::Error::from_raw_os_error(Errno::ROFS.raw_os_error()),
                    }
                    .into())
                },
                || denied,
            )
            .err()
            .unwrap();
            if denied {
                assert!(matches!(&error, LspErr::CommandSandbox), "{error}");
                continue;
            }
            assert!(
                matches!(&error, LspErr::Lock(LockErr::Open { path, source })
                    if path == Path::new("/runtime/admission.lock")
                        && source.raw_os_error() == Some(Errno::ROFS.raw_os_error())),
                "{error}"
            );
        }
    }

    #[test]
    fn command_sandbox_error_names_recovery() {
        let text = LspErr::CommandSandbox.to_string();
        for required in [
            "Operation not permitted",
            "agent's command sandbox",
            "blocks the socket connection to RimZ's language-server broker",
            "Rerun it bare",
            "redirect",
            "pipe",
            "`;`",
            "`&&`",
            "`$?`",
            "`VAR=`",
            "a command with a routine-command rule runs outside the sandbox",
            "`rimz lsp stop` and `rimz lsp attach` have no such rule",
            "`[agents] allow-routine-rimz = false`: approve running those outside the sandbox",
        ] {
            assert!(text.contains(required), "missing {required}: {text}");
        }
        for wrong in ["use grep", "`rimz lsp` ran", "commands outside `rimz lsp`"] {
            assert!(!text.contains(wrong), "has {wrong}: {text}");
        }
    }

    #[test]
    fn only_checkout_removal_and_lease_expiry_are_terminal() {
        for reason in [
            StopReason::Released,
            StopReason::NeverLeased,
            StopReason::CheckoutRemoved,
        ] {
            assert!(reason.is_terminal(), "{reason} ends the broker");
        }
        for reason in [
            StopReason::MemoryPressure,
            StopReason::Crashed,
            StopReason::StoppedByHand,
            StopReason::Recycled,
            StopReason::Untrusted,
        ] {
            assert!(!reason.is_terminal(), "{reason} permits restart");
        }
    }

    #[test]
    fn stop_reasons_preserve_wire_strings() {
        for text in ["idle", "evicted", "team done", "recycled", "untrusted"] {
            let reason = serde_json::from_value::<StopReason>(serde_json::json!(text));
            assert!(reason.is_ok(), "{text} must be a stop reason");
            assert_eq!(reason.as_ref().unwrap().to_string(), text);
            assert_eq!(serde_json::to_value(reason.unwrap()).unwrap(), text);
        }
        for (reason, text) in [
            (StopReason::Released, "released"),
            (StopReason::CheckoutRemoved, "checkout removed"),
            (StopReason::MemoryPressure, "memory pressure"),
            (StopReason::Crashed, "crashed"),
            (StopReason::StoppedByHand, "stopped by hand"),
            (StopReason::NeverLeased, "never leased"),
        ] {
            assert_eq!(serde_json::to_value(reason).unwrap(), text);
            assert_eq!(
                serde_json::from_value::<StopReason>(serde_json::json!(text)).unwrap(),
                reason
            );
            assert_eq!(reason.to_string(), text);
        }
    }

    #[test]
    fn registry_keys_are_stable_and_reject_path_components() {
        let key = key(Path::new("/checkout"), "rust").unwrap();
        assert_eq!(key.len(), 21);
        assert!(key.ends_with("-rust"));
        assert_eq!(key, super::key(Path::new("/checkout"), "rust").unwrap());
        assert!(super::key(Path::new("/checkout"), "../rust").is_err());
        assert!(
            directory_at(
                Path::new(&format!("/{}", "x".repeat(90))),
                Path::new("/checkout"),
                "rust"
            )
            .is_err()
        );
        assert!(
            directory_at(
                Path::new(&format!("/{}", "x".repeat(70))),
                Path::new("/checkout"),
                "rust"
            )
            .is_ok()
        );
    }

    fn sample_entry() -> Entry {
        Entry {
            kind: Some(crate::config::LspServerKind::RustAnalyzer),
            editor_check_on_save: Some(false),
            root: "/checkout".into(),
            project: Some("/project".into()),
            server: "rust".into(),
            nonce: "nonce".into(),
            broker_pid: 1,
            broker_start_token: "start".into(),
            server_pid: Some(2),
            server_start_token: Some("server-start".into()),
            state: State::Ready,
            started_at_ms: 100,
            ready_at_ms: Some(200),
            estimate_bytes: 8000,
            settings_hash: "hash".into(),
            request_count: 0,
            last_request_at_ms: None,
            peak_rss_kb: 6,
            restarts: 0,
            last_crash: None,
            attached: Vec::new(),
            leases: vec![Lease {
                launch_id: Some("launch-1".to_owned().into()),
                pid: 3,
                start_token: "lease-start".into(),
                since_ms: 200,
            }],
        }
    }

    #[test]
    fn unreadable_rows_are_skipped_recorded_once_and_never_swept() {
        let base = tempfile::tempdir().unwrap();
        let good = sample_entry();
        publish_at(
            &directory_at(base.path(), &good.root, &good.server).unwrap(),
            &good,
        )
        .unwrap();
        let garbage = base.path().join("garbage");
        std::fs::create_dir(&garbage).unwrap();
        std::fs::write(garbage.join("entry.json"), b"not json").unwrap();
        let mismatched = base.path().join("mismatched");
        std::fs::create_dir(&mismatched).unwrap();
        std::fs::write(
            mismatched.join("entry.json"),
            serde_json::to_vec(&good).unwrap(),
        )
        .unwrap();
        let newer = Entry {
            server: "newer".into(),
            ..sample_entry()
        };
        let newer_row = directory_at(base.path(), &newer.root, &newer.server).unwrap();
        std::fs::create_dir(&newer_row).unwrap();
        let state = serde_json::to_string(&State::Stopped {
            reason: StopReason::Released,
            at_ms: 1,
        })
        .unwrap()
        .replace("\"released\"", "\"from a newer build\"");
        let mut value = serde_json::to_value(&newer).unwrap();
        value["state"] = serde_json::from_str(&state).unwrap();
        std::fs::write(newer_row.join("entry.json"), value.to_string()).unwrap();
        let bad_rows = [garbage, mismatched, newer_row];

        let unreadable = || {
            crate::diag::lsp::recent()
                .into_iter()
                .filter(|record| {
                    record.event == "unreadable_entry" && record.root.starts_with(base.path())
                })
                .map(|record| record.root)
                .collect::<Vec<_>>()
        };
        assert_eq!(read_entries_at(base.path()).unwrap(), [good]);
        let mut recorded = unreadable();
        recorded.sort();
        let mut expected = bad_rows.to_vec();
        expected.sort();
        assert_eq!(recorded, expected);
        read_entries_at(base.path()).unwrap();
        assert_eq!(unreadable().len(), bad_rows.len());

        sweep_at(base.path()).unwrap();
        for row in &bad_rows {
            assert!(
                row.join("entry.json").exists(),
                "{} was swept",
                row.display()
            );
        }
    }

    #[test]
    fn registry_base_errors_stay_fatal() {
        let base = tempfile::tempdir().unwrap();
        assert!(
            read_entries_at(&base.path().join("absent"))
                .unwrap()
                .is_empty()
        );
        let file = base.path().join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(read_entries_at(&file).is_err());
    }

    #[test]
    fn registry_round_trip_and_kill_order() {
        let entry = sample_entry();
        assert_eq!(
            serde_json::from_value::<Entry>(serde_json::to_value(&entry).unwrap()).unwrap(),
            entry
        );
        let mut legacy = serde_json::to_value(&entry).unwrap();
        assert!(legacy.as_object().unwrap().contains_key("last_crash"));
        legacy.as_object_mut().unwrap().remove("last_crash");
        legacy.as_object_mut().unwrap().remove("attached");
        legacy.as_object_mut().unwrap().remove("kind");
        legacy
            .as_object_mut()
            .unwrap()
            .remove("editor_check_on_save");
        let parsed = serde_json::from_value::<Entry>(legacy);
        assert!(
            parsed.is_ok(),
            "legacy entries must remain readable: {parsed:?}"
        );
        let parsed = parsed.unwrap();
        assert!(parsed.attached.is_empty());
        assert!(parsed.kind.is_none());
        assert!(parsed.editor_check_on_save.is_none());
        let mut entries = vec![entry.clone(); 4];
        entries[0].server = "used-new".into();
        entries[0].request_count = 2;
        entries[0].last_request_at_ms = Some(400);
        entries[1].server = "unused-new".into();
        entries[1].started_at_ms = 300;
        entries[2].server = "used-old".into();
        entries[2].request_count = 1;
        entries[2].last_request_at_ms = Some(250);
        entries[3].server = "unused-old".into();
        kill_order(&mut entries);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.server.as_str())
                .collect::<Vec<_>>(),
            ["unused-old", "used-old", "unused-new", "used-new"]
        );
        entries[3].last_request_at_ms = entries[1].last_request_at_ms;
        entries[3].started_at_ms = 50;
        kill_order(&mut entries);
        assert_eq!(entries[1].server, "used-new");
    }

    #[test]
    fn dormant_state_preserves_stop_context() {
        for reason in [serde_json::Value::Null, serde_json::json!("idle")] {
            let value = serde_json::json!({"dormant": {"since_ms": 42, "reason": reason}});
            let state = serde_json::from_value::<State>(value.clone());
            assert!(
                state.is_ok(),
                "dormant must be addressable without a server"
            );
            assert_eq!(serde_json::to_value(state.unwrap()).unwrap(), value);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sweep_keeps_live_foreign_broker_and_sweeps_dead_foreign_broker() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let base = tempfile::tempdir().unwrap();
        let current_ns = crate::proc::pid_namespace_id().unwrap();
        let foreign_token = format!("ns:{current_ns}9:42");

        let mut live_entry = sample_entry();
        live_entry.root = base.path().join("live-root");
        live_entry.broker_pid = 999_999;
        live_entry.broker_start_token = foreign_token.clone();
        live_entry.leases[0].pid = 999_998;
        live_entry.leases[0].start_token = foreign_token.clone();
        let live_row = directory_at(base.path(), &live_entry.root, &live_entry.server).unwrap();
        publish_at(&live_row, &live_entry).unwrap();
        let listener = UnixListener::bind(live_row.join("sock")).expect("bind fake broker sock");
        let server_thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let _ = writeln!(stream, r#"{{"ok":true,"nonce":"nonce"}}"#);
            }
        });

        let mut dead_entry = sample_entry();
        dead_entry.root = base.path().join("dead-root");
        dead_entry.broker_pid = 999_997;
        dead_entry.broker_start_token = foreign_token.clone();
        dead_entry.leases[0].pid = 999_996;
        dead_entry.leases[0].start_token = foreign_token.clone();
        let dead_row = directory_at(base.path(), &dead_entry.root, &dead_entry.server).unwrap();
        publish_at(&dead_row, &dead_entry).unwrap();
        std::fs::write(dead_row.join("sock"), b"").unwrap();

        let foreign_project = base.path().join("host-room-project");
        std::fs::create_dir_all(&foreign_project).unwrap();
        let resolved =
            crate::workspace::WorkspaceResolver::resolve(&foreign_project, None).unwrap();
        let ws_paths =
            crate::disk::paths::StatePaths::for_workspace(resolved.workspace_id.clone()).unwrap();
        let mut rec = crate::workspace::record::WorkspaceRecord::from_resolved(&resolved);
        rec.rimz_bin = Some(PathBuf::from("/usr/bin/rimz"));
        rec.host_pid_ns = Some(format!("{current_ns}9"));
        crate::workspace::record::write(&ws_paths, &rec).unwrap();
        let mut crashed_host_entry = sample_entry();
        crashed_host_entry.root = foreign_project.clone();
        crashed_host_entry.project = Some(foreign_project);
        crashed_host_entry.broker_pid = 999_995;
        crashed_host_entry.broker_start_token = foreign_token.clone();
        crashed_host_entry.leases[0].pid = 999_994;
        crashed_host_entry.leases[0].start_token = foreign_token;
        let crashed_row = directory_at(
            base.path(),
            &crashed_host_entry.root,
            &crashed_host_entry.server,
        )
        .unwrap();
        publish_at(&crashed_row, &crashed_host_entry).unwrap();

        crate::proc::with_host_pid_ns_authority(false, || {
            assert_eq!(
                live_entry.broker_liveness(),
                crate::proc::ProcessLiveness::ForeignNamespace
            );
            assert!(
                !dead_entry.broker_is_alive(),
                "foreign-namespace broker must not pass same-namespace broker_is_alive"
            );
            assert!(
                !dead_entry.has_live_lease_holder(),
                "host observer must not treat dead foreign lease holder as live"
            );
            assert!(
                crashed_host_entry.has_live_lease_holder(),
                "foreign observer must preserve host lease holder so the host can revive"
            );

            let live = sweep_at(base.path()).unwrap();
            let _ = server_thread.join();
            assert_eq!(live, [live_entry]);
            assert!(live_row.join("entry.json").exists());
            assert!(
                !dead_row.exists(),
                "dead foreign-namespace broker directory must be swept"
            );
            assert!(
                crashed_row.join("entry.json").exists(),
                "foreign observer must keep crashed host broker row when host lease exists"
            );
        });
    }

    #[test]
    fn checkout_entries_falls_back_to_lexical_normalization_after_checkout_removal() {
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let removed = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(removed.path()).unwrap();
        drop(removed);
        assert!(!canonical.exists());

        let mut entry = sample_entry();
        entry.root = canonical.clone();
        entry.server = "removed_worktree".into();
        let row = directory(&entry.root, &entry.server).unwrap();
        let _cleanup = Cleanup(row);
        publish(&entry).unwrap();

        let direct: Vec<_> = checkout_entries(&canonical).unwrap().collect();
        let unnormalized: Vec<_> = checkout_entries(&canonical.join("sub").join(".."))
            .unwrap()
            .collect();
        assert_eq!(direct, [entry.clone()]);
        assert_eq!(unnormalized, [entry]);
    }

    #[test]
    fn sweep_at_keeps_live_local_broker_without_connecting_to_its_socket() {
        use std::io::ErrorKind;
        use std::os::unix::net::UnixListener;

        let base = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let mut entry = sample_entry();
        entry.root = base.path().join("live-local");
        entry.broker_pid = pid;
        entry.broker_start_token = crate::proc::process_start_token(pid).unwrap();
        let row = directory_at(base.path(), &entry.root, &entry.server).unwrap();
        publish_at(&row, &entry).unwrap();
        let listener = UnixListener::bind(row.join("sock")).unwrap();
        listener.set_nonblocking(true).unwrap();

        let live = sweep_at(base.path()).unwrap();
        assert_eq!(live, [entry]);
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock),
            "sweep_at must not connect to a live local broker socket"
        );
    }

    #[test]
    fn acknowledge_all_skips_dead_brokers() {
        use std::os::unix::net::UnixListener;
        let base = tempfile::tempdir().unwrap();
        let mut dead = sample_entry();
        dead.server = "dead".into();
        dead.broker_pid = std::process::id();
        dead.broker_start_token = "old".into();
        let mut live = sample_entry();
        live.broker_pid = std::process::id();
        live.broker_start_token = crate::proc::process_start_token(live.broker_pid).unwrap();
        let row = directory_at(base.path(), &live.root, &live.server).unwrap();
        std::fs::create_dir_all(&row).unwrap();
        let listener = UnixListener::bind(row.join("sock")).unwrap();
        let nonce = live.nonce.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            writeln!(stream, "{{\"ok\":true,\"nonce\":\"{nonce}\"}}").unwrap();
            line
        });
        let op = serde_json::json!({"op": "release", "launch_id": null, "pid": 1});
        acknowledge_all_at(base.path(), [dead, live], &op).unwrap();
        assert!(server.join().unwrap().contains("\"release\""));
    }
}
