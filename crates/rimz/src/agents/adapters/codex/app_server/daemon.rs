//! Codex dedicated and legacy managed daemon lifecycle and stale recovery.
//!
//! Provider commands run from durable `CODEX_HOME`. Recovery signals only the
//! updater whose PID records, process start times, ownership, executable, argv,
//! and sole zombie child prove the known upstream stale-daemon shape.
//! Each namespace keeps its app/updater records paired. Pending thread restore
//! handoffs block history moves even when neither daemon is running.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::super::CodexAdapter;
use crate::agents::capabilities::LaunchCapability;
use crate::agents::runtime_control::DaemonSessions;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const PID_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(2);
const RECOVERY_POLL: Duration = Duration::from_millis(25);
const START_RETRY_DELAY: Duration = Duration::from_secs(3);

struct Namespace {
    package: &'static str,
    app_record: &'static str,
    updater_record: &'static str,
}

const NAMESPACES: [Namespace; 2] = [
    Namespace {
        package: "packages/app-server-daemon",
        app_record: "daemon.pid",
        updater_record: "daemon-updater.pid",
    },
    Namespace {
        package: "packages/standalone",
        app_record: "app-server.pid",
        updater_record: "app-server-updater.pid",
    },
];

impl Namespace {
    fn binary_relative(&self, home: &Path) -> Option<PathBuf> {
        ["current/bin/codex", "current/codex"]
            .into_iter()
            .map(|suffix| Path::new(self.package).join(suffix))
            .find(|relative| home.join(relative).is_file())
    }
}

/// Official managed installer surfaced by readiness guidance.
const INSTALL_COMMAND: &str = "curl -fsSL https://chatgpt.com/codex/install.sh | sh";
/// Provider lifecycle command that refreshes both the app-server and updater.
/// Shell expansion preserves non-UTF-8 environment bytes and mirrors
/// [`CodexAdapter::config_home`]'s empty-value fallback without trusting `codex` on PATH.
fn recycle_command(binary_relative: &Path) -> String {
    format!(
        "cd ~; \"${{CODEX_HOME:-$HOME/.codex}}/{}\" app-server daemon bootstrap --remote-control",
        binary_relative.display()
    )
}

/// A live managed updater still executes a different release from
/// the current managed binary. Codex's update loop can restart the shared
/// app-server while this skew persists, disconnecting every attached client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdaterSkew {
    pub updater_pid: u32,
    pub updater_exe: PathBuf,
    pub managed_exe: PathBuf,
    pub updater_exe_deleted: bool,
    managed_bin_relative: PathBuf,
}

fn managed_missing_guidance() -> String {
    format!(
        "Codex remote-control is enabled (`[remote_control] codex = true`) but the \
                 managed Codex install is missing, so `rimz start` brings the \
                 room up without the Codex remote-control host.\n\
                 `codex remote-control start` boots its app-server daemon from \
                 `$CODEX_HOME/{dedicated}/current/bin/codex` (an existing `{legacy}` install \
                 is also accepted; CODEX_HOME defaults to `~/.codex`); a `codex` on PATH is a \
                 different binary and does not satisfy it.\n\n\
                 Install it with:\n    {INSTALL_COMMAND}\n\n\
                 then re-run to enable the host, or set `[remote_control] codex = false` to \
                 silence this.",
        dedicated = NAMESPACES[0].package,
        legacy = NAMESPACES[1].package,
    )
}

impl std::fmt::Display for UpdaterSkew {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let deleted = if self.updater_exe_deleted {
            " (deleted)"
        } else {
            ""
        };
        write!(
            f,
            "Codex remote-control updater version skew:\n\
                 updater pid: {}\n\
                 updater exe: {}{}\n\
                 managed exe: {}\n\
             The next successful hourly updater pass will restart the shared app-server, then \
             replace the updater with the managed binary. This should clear the skew \
             automatically, but it disconnects every daemon-backed Codex session.\n\n\
             To choose the timing, run one provider-owned bootstrap while no valuable Codex turns \
             are running:\n    {}\n\
             This restarts both provider processes and disconnects daemon-backed Codex sessions \
             once; resume them afterwards. A `remote-control stop` / `start` pair restarts only the \
             app-server and does not clear updater skew.",
            self.updater_pid,
            self.updater_exe.display(),
            deleted,
            self.managed_exe.display(),
            recycle_command(&self.managed_bin_relative),
        )
    }
}

pub fn readiness(
    enabled: bool,
    login_env: &BTreeMap<String, String>,
) -> crate::agents::runtime_control::RuntimeControlReadiness {
    use crate::agents::runtime_control::{RuntimeControlIssue, RuntimeControlReadiness};

    if !enabled {
        RuntimeControlReadiness::Disabled
    } else if managed_bin(login_env).is_some() {
        RuntimeControlReadiness::Ready { host_argv: None }
    } else {
        RuntimeControlReadiness::Uninstalled(RuntimeControlIssue::new(
            "codex",
            "standalone_missing",
            crate::blocker::Blocker::new(managed_missing_guidance()),
        ))
    }
}

/// Report a fully identified live updater whose executable differs from the
/// managed release while the daemon control socket is present.
///
/// This is diagnostic only. A healthy but skewed daemon keeps serving until
/// its next successful update pass or a user-scheduled provider bootstrap;
/// RimZ does not choose the disruptive timing this warning exists to explain.
pub fn updater_skew(login_env: &BTreeMap<String, String>) -> Option<UpdaterSkew> {
    let home = CodexAdapter.config_home(login_env)?;
    updater_skew_under(&home)
}

/// The threads the app-server Codex recorded under this login's home holds
/// loaded: the sessions whose history it appends by path. Read-only. An absent
/// record or one whose process is confirmed dead is clear unless a pending
/// restore handoff is present; an unreadable or malformed PID record fails
/// closed as unknown without opening a socket.
pub fn writes_history(login_env: &BTreeMap<String, String>) -> DaemonSessions {
    CodexAdapter
        .config_home(login_env)
        .map_or(DaemonSessions::Clear, |home| {
            sessions_under(&home, super::loaded_threads_timeout(login_env))
        })
}

/// Asks the control socket under `home` alone: the socket override of the
/// login env could name another account's daemon.
fn sessions_under(home: &Path, timeout: Duration) -> DaemonSessions {
    if home.join("app-server-daemon/loaded-threads.json").exists() {
        return DaemonSessions::Unknown;
    }
    match app_server_state(home) {
        AppServerState::NotRunning => return DaemonSessions::Clear,
        AppServerState::Unknown => return DaemonSessions::Unknown,
        AppServerState::Running => {}
    }
    let loaded = super::CodexAppServer::connect_daemon_at(&control_socket(home), timeout)
        .and_then(|mut client| client.loaded_threads().ok());
    match loaded {
        None => DaemonSessions::Unknown,
        Some(ids) => {
            NonZeroUsize::new(ids.len()).map_or(DaemonSessions::Clear, DaemonSessions::Live)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppServerState {
    Running,
    NotRunning,
    Unknown,
}

fn app_server_state(home: &Path) -> AppServerState {
    let mut unknown = false;
    for namespace in &NAMESPACES {
        match read_pid_record(&home.join("app-server-daemon").join(namespace.app_record)) {
            Ok(Some(app))
                if pid_record_matches(&app)
                    && crate::proc::stat_metrics(app.pid)
                        .is_some_and(|metrics| metrics.state != 'Z') =>
            {
                return AppServerState::Running;
            }
            Ok(_) => {}
            Err(()) => unknown = true,
        }
    }
    if unknown {
        AppServerState::Unknown
    } else {
        AppServerState::NotRunning
    }
}

#[cfg(test)]
fn app_server_runs_under(home: &Path) -> bool {
    app_server_state(home) == AppServerState::Running
}

/// The daemon's control socket under a Codex home.
pub(super) fn control_socket(home: &Path) -> PathBuf {
    home.join("app-server-control")
        .join("app-server-control.sock")
}

fn updater_skew_under(home: &Path) -> Option<UpdaterSkew> {
    if !control_socket(home).exists() {
        return None;
    }
    NAMESPACES
        .iter()
        .find_map(|namespace| updater_skew_in(home, namespace))
}

fn updater_skew_in(home: &Path, namespace: &Namespace) -> Option<UpdaterSkew> {
    let updater = read_pid_record(
        &home
            .join("app-server-daemon")
            .join(namespace.updater_record),
    )
    .ok()
    .flatten()?;
    if !pid_record_matches(&updater) {
        return None;
    }
    let metrics = crate::proc::stat_metrics(updater.pid)?;
    if matches!(metrics.state, 'Z' | 'X')
        || crate::proc::real_uid(updater.pid)? != crate::proc::own_uid()?
    {
        return None;
    }
    let (updater_executable, deleted) = crate::proc::exe_path(updater.pid)?;
    if !managed_executable(home, &updater_executable) {
        return None;
    }
    let argv = crate::proc::argv(updater.pid)?;
    if !updater_argv(home, &argv) {
        return None;
    }
    let managed_bin_relative = namespace.binary_relative(home)?;
    let managed_executable = std::fs::canonicalize(home.join(&managed_bin_relative)).ok()?;
    classify_updater_skew(
        updater.pid,
        updater_executable,
        managed_executable,
        deleted,
        managed_bin_relative,
    )
}

fn classify_updater_skew(
    updater_pid: u32,
    updater_exe: PathBuf,
    managed_exe: PathBuf,
    updater_exe_deleted: bool,
    managed_bin_relative: PathBuf,
) -> Option<UpdaterSkew> {
    let resolved_updater =
        std::fs::canonicalize(&updater_exe).unwrap_or_else(|_| updater_exe.clone());
    (updater_exe_deleted || release_path(&resolved_updater) != release_path(&managed_exe))
        .then_some(UpdaterSkew {
            updater_pid,
            updater_exe,
            managed_exe,
            updater_exe_deleted,
            managed_bin_relative,
        })
}

fn release_path(executable: &Path) -> &Path {
    executable
        .ancestors()
        .find(|path| {
            path.parent().is_some_and(|parent| {
                parent.file_name() == Some(OsStr::new("releases"))
                    && parent.parent().is_some_and(|root| {
                        NAMESPACES
                            .iter()
                            .any(|namespace| root.ends_with(namespace.package))
                    })
            })
        })
        .unwrap_or(executable)
}

/// Ensure the enabled per-user daemon once the managed binary resolves.
pub fn ensure(enabled: bool, login_env: &BTreeMap<String, String>) {
    let home = CodexAdapter.config_home(login_env);
    let managed = home.as_deref().and_then(managed_bin_under);
    if !should_ensure(enabled, managed.is_some()) {
        return;
    }
    let (Some(home), Some(bin)) = (home, managed) else {
        return;
    };
    if recover_stale(&home) {
        tracing::warn!(
            "recovered a stale Codex daemon updater after its app-server became a zombie"
        );
    }
    spawn(&bin, &home, login_env);
}

/// Apply one synchronous start/stop transition, retrying once after a fully
/// verified stale-updater recovery or, for start, after a provider teardown
/// settle delay.
pub fn reconcile(enabled: bool, login_env: &BTreeMap<String, String>) -> Result<(), ControlError> {
    let Some(home) = CodexAdapter.config_home(login_env) else {
        return Ok(());
    };
    let Some(bin) = managed_bin_under(&home) else {
        return Ok(());
    };
    let argv = command(&bin, enabled);
    let Err(first_error) = run_command(&argv, enabled, &home, login_env) else {
        return Ok(());
    };
    match failed_command_retry(enabled, recover_stale(&home)) {
        FailedCommandRetry::AfterStaleRecovery => {
            tracing::warn!(
                action = action(enabled),
                "recovered a stale Codex daemon updater after its app-server became a zombie",
            );
            run_command(&argv, enabled, &home, login_env)
        }
        FailedCommandRetry::AfterStartSettle => {
            tracing::warn!(
                action = action(enabled),
                error = %first_error,
                retry_delay_secs = START_RETRY_DELAY.as_secs(),
                "Codex remote-control start failed during daemon teardown; retrying after settle delay",
            );
            std::thread::sleep(START_RETRY_DELAY);
            run_command(&argv, enabled, &home, login_env)
        }
        FailedCommandRetry::None => Err(first_error),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailedCommandRetry {
    AfterStaleRecovery,
    AfterStartSettle,
    None,
}

fn failed_command_retry(enabled: bool, recovered_stale: bool) -> FailedCommandRetry {
    if recovered_stale {
        FailedCommandRetry::AfterStaleRecovery
    } else if enabled {
        FailedCommandRetry::AfterStartSettle
    } else {
        FailedCommandRetry::None
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    #[error("could not {action} Codex remote control: {source}")]
    Command {
        action: &'static str,
        #[source]
        source: std::io::Error,
    },
    #[error("Codex remote-control {action} timed out after {secs}s using {}", program.display())]
    Timeout {
        action: &'static str,
        program: PathBuf,
        secs: u64,
    },
    #[error(
        "Codex remote-control {action} failed with {status} using {}: {stderr}",
        program.display()
    )]
    Exit {
        action: &'static str,
        program: PathBuf,
        status: std::process::ExitStatus,
        stderr: String,
    },
}

fn run_command(
    argv: &[String],
    enabled: bool,
    home: &Path,
    login_env: &BTreeMap<String, String>,
) -> Result<(), ControlError> {
    let Some(mut command) = control_command(argv, home, login_env) else {
        return Ok(());
    };
    command.stdin(Stdio::null());
    let output =
        crate::proc::run_bounded_output(&mut command, CONTROL_TIMEOUT).map_err(|source| {
            ControlError::Command {
                action: action(enabled),
                source,
            }
        })?;
    let program = PathBuf::from(&argv[0]);
    if output.timed_out {
        return Err(ControlError::Timeout {
            action: action(enabled),
            program,
            secs: CONTROL_TIMEOUT.as_secs(),
        });
    }
    if !output.status.success() {
        return Err(ControlError::Exit {
            action: action(enabled),
            program,
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(())
}

fn action(enabled: bool) -> &'static str {
    if enabled { "start" } else { "stop" }
}

fn command(bin: &Path, enabled: bool) -> Vec<String> {
    vec![
        bin.to_string_lossy().into_owned(),
        "remote-control".to_owned(),
        action(enabled).to_owned(),
    ]
}

fn control_command(
    argv: &[String],
    home: &Path,
    login_env: &BTreeMap<String, String>,
) -> Option<Command> {
    let (program, args) = argv.split_first()?;
    let mut command = crate::child_process::command(program);
    configure_control_command(&mut command, args, home, login_env);
    Some(command)
}

fn configure_control_command(
    command: &mut Command,
    args: &[String],
    home: &Path,
    login_env: &BTreeMap<String, String>,
) {
    command.args(args).current_dir(home);
    crate::agents::adapters::codex::forward_login_env(command, login_env);
}

fn spawn(bin: &Path, home: &Path, login_env: &BTreeMap<String, String>) {
    let argv = command(bin, true);
    let Some((program, args)) = argv.split_first() else {
        return;
    };
    if let Err(err) = crate::child_process::spawn_detached_reaped(
        program,
        |cmd| {
            configure_control_command(cmd, args, home, login_env);
            Ok(())
        },
        "codex-daemon",
    ) {
        tracing::warn!(error = %err, "failed to spawn the codex app-server daemon");
    }
}

/// Managed binary, preferring the dedicated package over the legacy package.
fn managed_bin(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    managed_bin_under(&CodexAdapter.config_home(login_env)?)
}

fn managed_bin_under(home: &Path) -> Option<PathBuf> {
    NAMESPACES
        .iter()
        .find_map(|namespace| namespace.binary_relative(home))
        .map(|relative| home.join(relative))
}

fn should_ensure(enabled: bool, managed_present: bool) -> bool {
    enabled && managed_present
}

/// PID, required `ps -o lstart` text, and optional native identity recorded by Codex.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PidRecord {
    pid: u32,
    process_start_time: String,
    #[cfg(target_os = "linux")]
    #[serde(default, alias = "linuxProcessIdentity")]
    process_identity: Option<serde_json::Value>,
}

#[cfg(target_os = "linux")]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinuxProcessIdentity {
    boot_id: String,
    start_ticks: u64,
}

struct ProcessSnapshot {
    app_state: char,
    app_parent: u32,
    app_uid: u32,
    app_identity_matches: bool,
    updater_state: char,
    updater_uid: u32,
    updater_identity_matches: bool,
    updater_exe: PathBuf,
    updater_argv: Vec<OsString>,
    updater_children: Vec<u32>,
}

fn recover_stale(home: &Path) -> bool {
    if control_socket(home).exists() {
        return false;
    }
    NAMESPACES
        .iter()
        .any(|namespace| recover_stale_in(home, namespace))
}

fn recover_stale_in(home: &Path, namespace: &Namespace) -> bool {
    let state_dir = home.join("app-server-daemon");
    let Ok(Some(app)) = read_pid_record(&state_dir.join(namespace.app_record)) else {
        return false;
    };
    let Ok(Some(updater)) = read_pid_record(&state_dir.join(namespace.updater_record)) else {
        return false;
    };
    let Some(snapshot) = process_snapshot(&app, &updater) else {
        return false;
    };
    let Some(updater_pid) = stale_updater_pid(home, &app, &updater, &snapshot) else {
        return false;
    };
    if !terminate_updater(updater_pid) {
        return false;
    }

    let deadline = Instant::now() + RECOVERY_TIMEOUT;
    loop {
        if !pid_record_matches(&app) && !pid_record_matches(&updater) {
            return true;
        }
        if Instant::now() >= deadline {
            tracing::warn!(
                app_pid = app.pid,
                updater_pid,
                "Codex stale-daemon recovery timed out waiting for provider processes to exit",
            );
            return false;
        }
        std::thread::sleep(RECOVERY_POLL);
    }
}

fn read_pid_record(path: &Path) -> Result<Option<PidRecord>, ()> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let record = serde_json::from_slice::<PidRecord>(&bytes).map_err(|_| ())?;
    if record.pid > 0 && !record.process_start_time.trim().is_empty() {
        Ok(Some(record))
    } else {
        Err(())
    }
}

fn process_snapshot(app: &PidRecord, updater: &PidRecord) -> Option<ProcessSnapshot> {
    let app_metrics = crate::proc::stat_metrics(app.pid)?;
    if app_metrics.state != 'Z' {
        return None;
    }
    let (_, app_parent) = crate::proc::comm_and_ppid(app.pid)?;
    let updater_metrics = crate::proc::stat_metrics(updater.pid)?;
    Some(ProcessSnapshot {
        app_state: app_metrics.state,
        app_parent,
        app_uid: crate::proc::real_uid(app.pid)?,
        app_identity_matches: pid_record_matches(app),
        updater_state: updater_metrics.state,
        updater_uid: crate::proc::real_uid(updater.pid)?,
        updater_identity_matches: pid_record_matches(updater),
        updater_exe: crate::proc::exe_path(updater.pid)?.0,
        updater_argv: crate::proc::argv(updater.pid)?,
        updater_children: crate::proc::children(updater.pid),
    })
}

fn stale_updater_pid(
    home: &Path,
    app: &PidRecord,
    updater: &PidRecord,
    snapshot: &ProcessSnapshot,
) -> Option<u32> {
    let own_uid = crate::proc::own_uid()?;
    let expected_children = [app.pid];
    (app.pid != updater.pid
        && snapshot.app_state == 'Z'
        && snapshot.app_parent == updater.pid
        && snapshot.app_uid == own_uid
        && snapshot.app_identity_matches
        && !matches!(snapshot.updater_state, 'Z' | 'X')
        && snapshot.updater_uid == own_uid
        && snapshot.updater_identity_matches
        && managed_executable(home, &snapshot.updater_exe)
        && updater_argv(home, &snapshot.updater_argv)
        && snapshot.updater_children.as_slice() == expected_children)
        .then_some(updater.pid)
}

fn managed_executable(home: &Path, executable: &Path) -> bool {
    NAMESPACES
        .iter()
        .any(|namespace| executable.starts_with(home.join(namespace.package)))
        && executable.file_name() == Some(OsStr::new("codex"))
}

fn updater_argv(home: &Path, argv: &[OsString]) -> bool {
    let [program, app_server, daemon, update_loop, rest @ ..] = argv else {
        return false;
    };
    managed_executable(home, Path::new(program))
        && app_server == "app-server"
        && daemon == "daemon"
        && update_loop == "pid-update-loop"
        && (rest.is_empty()
            || matches!(rest, [flag, release] if flag == "--restore-release" && !release.is_empty()))
}

fn pid_record_matches(record: &PidRecord) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(identity) = record
        .process_identity
        .as_ref()
        .and_then(|value| LinuxProcessIdentity::deserialize(value).ok())
        && let Some(boot_id) = crate::proc::boot_id()
    {
        if boot_id != identity.boot_id {
            return false;
        }
        if let Some(metrics) = crate::proc::stat_metrics(record.pid) {
            return metrics.start_ticks == identity.start_ticks;
        }
    }
    let pid = record.pid.to_string();
    let mut command = crate::child_process::command("ps");
    command
        .args(["-p", &pid, "-o", "lstart="])
        .stdin(Stdio::null());
    crate::proc::run_bounded_output(&mut command, PID_PROBE_TIMEOUT).is_ok_and(|output| {
        !output.timed_out
            && output.status.success()
            && String::from_utf8_lossy(&output.stdout).trim() == record.process_start_time
    })
}

#[cfg(unix)]
fn terminate_updater(pid: u32) -> bool {
    use nix::errno::Errno;
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    match kill(Pid::from_raw(pid), Signal::SIGTERM) {
        Ok(()) | Err(Errno::ESRCH) => true,
        Err(err) => {
            tracing::warn!(pid, error = %err, "failed to terminate stale Codex daemon updater");
            false
        }
    }
}

#[cfg(not(unix))]
fn terminate_updater(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests;
