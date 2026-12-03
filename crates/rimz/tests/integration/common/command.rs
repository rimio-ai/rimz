//! Bounded subprocess helpers for integration tests.

use std::io::{self, Read, Seek};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// Ambient session prefixes a developer's live room leaks into the suite: the
/// `RIMZ_*` identity pin redirects workspace resolution, and the `ZELLIJ*` /
/// `TMUX*` variables flip backend detection onto the real session. Prefix
/// matching keeps a new pin covered without touching this list.
const AMBIENT_SESSION_PREFIXES: [&str; 3] = ["RIMZ_", "ZELLIJ", "TMUX"];

/// Exact ambient keys with no shared prefix. `INVOCATION_ID` is set by systemd
/// in every process it starts as a unit, which is how a RimZ pane runs on a
/// systemd host. The loop scheduler reads it as "we are under systemd" and
/// fires tasks through `systemd-run --user --scope`, but the fixture points
/// `XDG_RUNTIME_DIR` at a tempdir with no user bus socket, so the scope spawn
/// dies with "Failed to connect to user scope bus" and the task never runs.
/// CI never sets it, so the suite is green there and red in a pane. Scrubbing
/// it puts both on the plain detached-spawn path; `detect_host`'s systemd
/// branch keeps its own unit coverage in `cli::loop_timer`.
/// `ENV`, `BASH_ENV`, and `ZDOTDIR` point shells at host startup files; an
/// interactive `/bin/sh` pane sources `ENV`, so dropping them keeps the pinned
/// shell off host startup files (each test home seeds its own `.profile` that
/// resets `PATH` for login shells).
/// Claude traffic switches likewise belong to the fixture: inheriting them
/// disables remote control regardless of the test's configured settings.
const AMBIENT_SESSION_KEYS: [&str; 8] = [
    "BROWSER",
    "ENV",
    "BASH_ENV",
    "ZDOTDIR",
    "INVOCATION_ID",
    "DISABLE_GROWTHBOOK",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
    "GROK_FOLDER_TRUST",
];

/// Provider state and config paths outside the home key each adapter declares
/// through `config_home_env_keys`, which [`provider_home_keys`] reads directly.
const PROVIDER_SIDECAR_KEYS: [&str; 9] = [
    "MAVIS_DATA_DIR",
    "CODEX_SQLITE_HOME",
    "COPILOT_OTEL_FILE_EXPORTER_PATH",
    "GROK_AUTH_PATH",
    "PI_AGENT_DIR",
    "PI_CODING_AGENT_SESSION_DIR",
    "QWEN_CODE_SYSTEM_DEFAULTS_PATH",
    "QWEN_CODE_SYSTEM_SETTINGS_PATH",
    "QWEN_RUNTIME_DIR",
];

/// Provider home and config locations the adapters resolve ahead of `HOME`. An
/// agent launched on a named account runs with, say, `CODEX_HOME` pointing at
/// that account, and its `cargo xtask test` children inherit it: without this
/// scrub every spawned `rimz` installs and uninstalls hooks in, and starts real
/// agents against, the developer's real account instead of the fixture `HOME`.
/// Each adapter's own home keys come from its definition, so a new adapter is
/// covered without touching this file. So does its database-home key
/// (`CODEX_SQLITE_HOME`), which a shared account exports to every child and
/// which a launch leaves standing when the ambient environment sets it.
/// `RIMZ_*` overrides such as `RIMZ_ANTIGRAVITY_HOME` are covered by the prefix.
pub(super) fn provider_home_keys() -> impl Iterator<Item = &'static str> {
    rimz::agents::all_definitions()
        .flat_map(|definition| {
            definition
                .config_home_env_keys()
                .iter()
                .copied()
                .chain(definition.shared_database_home_env_key())
                .chain(definition.shared_login_home_env_key())
        })
        .chain(PROVIDER_SIDECAR_KEYS)
}

/// The fixture's `RIMZ_CODEX_BIN`: a path that never exists, so a room reads
/// codex as not installed on every host, as CI does. It opens no broker pane,
/// its account pass starts no `codex`, whatever `PATH` holds, and a snapshot's
/// detached context refresh cannot cold-start the host's `codex app-server`
/// and rewrite a session sidecar mid-test.
const MISSING_CODEX_BIN: &str = "/nonexistent/rimz-fixture-codex";

const MISSING_PRESSURE_ROOT: &str = "/nonexistent/rimz-fixture-pressure";

/// The ambient environment keys [`ScrubSessionEnvExt::scrub_session_env`]
/// drops from a child.
fn ambient_session_keys() -> impl Iterator<Item = String> {
    std::env::vars_os()
        .filter_map(|(key, _)| {
            let key = key.into_string().ok()?;
            AMBIENT_SESSION_PREFIXES
                .iter()
                .any(|prefix| key.starts_with(prefix))
                .then_some(key)
        })
        .chain(AMBIENT_SESSION_KEYS.into_iter().map(str::to_owned))
        .chain(provider_home_keys().map(str::to_owned))
}

/// Drop every ambient RimZ/mux session variable and shell startup file key
/// (`ENV`, `BASH_ENV`, `ZDOTDIR`) from a child's environment, and pin
/// `SHELL=/bin/sh`, so a suite run from inside a live RimZ room behaves like a
/// clean shell on every host. Apply at builder construction: a test that *sets*
/// one of these afterwards wins over the scrub, while a launch through the
/// pinned shell reads the home's `.profile`
/// ([`LOGIN_PROFILE`](super::env::LOGIN_PROFILE)). Every builder that runs
/// `rimz` or creates a mux server goes through this — a mux server captures the
/// spawning environment and hands it to every pane it ever creates. Point
/// `RIMZ_CODEX_BIN` at a missing path, so no fixture child starts the
/// developer's installed codex; a test about codex behaviour sets it afterwards
/// to the app-server stub or its own fake. Set `RIMZ_PRICING_OFFLINE=1` so
/// pricing never fetches live lists; a test needing prices seeds its own cache,
/// and one testing a real fetch sets the switch to `0` afterwards. Point
/// `RIMZ_TEST_PRESSURE_ROOT` at a missing root, so no child reads the host's
/// PSI; a pressure test supplies its fixture root afterwards. Under coverage,
/// point child profile output at the null device: several fixtures intentionally
/// SIGKILL long-lived child `rimz` processes, and a half-written `.profraw`
/// poisons the merge even though the test process itself exited cleanly.
///
/// A change here also runs `cargo xtask test -P journey` and `-P live`,
/// which `gate` does not run (docs/contributing/integration-tests.md,
/// Live backend and journey tests).
pub trait ScrubSessionEnvExt {
    fn scrub_session_env(&mut self) -> &mut Self;
}

impl ScrubSessionEnvExt for Command {
    fn scrub_session_env(&mut self) -> &mut Self {
        for key in ambient_session_keys() {
            self.env_remove(key);
        }
        self.env("SHELL", "/bin/sh");
        self.env("RIMZ_CODEX_BIN", MISSING_CODEX_BIN);
        self.env("RIMZ_PRICING_OFFLINE", "1");
        self.env("RIMZ_TEST_PRESSURE_ROOT", MISSING_PRESSURE_ROOT);
        suppress_child_coverage(self);
        self
    }
}

impl ScrubSessionEnvExt for portable_pty::CommandBuilder {
    fn scrub_session_env(&mut self) -> &mut Self {
        for key in ambient_session_keys() {
            self.env_remove(key);
        }
        self.env("SHELL", "/bin/sh");
        self.env("RIMZ_CODEX_BIN", MISSING_CODEX_BIN);
        self.env("RIMZ_PRICING_OFFLINE", "1");
        self.env("RIMZ_TEST_PRESSURE_ROOT", MISSING_PRESSURE_ROOT);
        suppress_pty_child_coverage(self);
        self
    }
}

fn suppress_child_coverage(cmd: &mut Command) {
    if std::env::var_os("LLVM_PROFILE_FILE").is_some() {
        cmd.env("LLVM_PROFILE_FILE", profile_sink());
    }
}

fn suppress_pty_child_coverage(cmd: &mut portable_pty::CommandBuilder) {
    if std::env::var_os("LLVM_PROFILE_FILE").is_some() {
        cmd.env("LLVM_PROFILE_FILE", profile_sink());
    }
}

fn profile_sink() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

/// Wall-time bound for any bounded child command, a mux control call or a full
/// room workflow alike: it turns a wedged child into a named failure long
/// before nextest's slow-timeout. The shim fixtures publish the records a live
/// room's writers would, so no designed wait eats into it; the headroom is for
/// loaded hosts.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const POLL_STEP: Duration = Duration::from_millis(10);
const TIMEOUT_OUTPUT_CONTEXT_BYTES: usize = 8 * 1024;

pub trait CommandTimeoutExt {
    fn bounded_output(&mut self) -> io::Result<Output>;

    fn bounded_output_within(&mut self, timeout: Duration) -> io::Result<Output>;

    fn bounded_status(&mut self) -> io::Result<ExitStatus>;

    fn assert_success_within_timeout(&mut self, label: &str) -> ExitStatus;
}

impl CommandTimeoutExt for Command {
    fn bounded_output(&mut self) -> io::Result<Output> {
        self.bounded_output_within(COMMAND_TIMEOUT)
    }

    fn bounded_output_within(&mut self, timeout: Duration) -> io::Result<Output> {
        let debug = format!("{self:?}");
        isolate_process_group(self);
        let mut child = self
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdout = child.stdout.take().map(drain_pipe);
        let stderr = child.stderr.take().map(drain_pipe);
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(Output {
                    status,
                    stdout: join_pipe(stdout),
                    stderr: join_pipe(stderr),
                });
            }
            if Instant::now() >= deadline {
                kill_process_group(&mut child);
                let _ = child.wait();
                let stdout = join_pipe(stdout);
                let stderr = join_pipe(stderr);
                return Err(timeout_error(&debug, timeout, &stdout, &stderr));
            }
            thread::sleep(POLL_STEP);
        }
    }

    fn bounded_status(&mut self) -> io::Result<ExitStatus> {
        bounded_status_with_stderr(self, Stdio::null())
    }

    fn assert_success_within_timeout(&mut self, label: &str) -> ExitStatus {
        // A file, not a pipe: a daemon the command leaves running inherits
        // stderr, and a pipe would never reach end of file.
        let mut stderr = tempfile::tempfile().expect("stderr capture file");
        let status = bounded_status_with_stderr(
            self,
            stderr.try_clone().expect("stderr capture handle").into(),
        )
        .unwrap_or_else(|err| panic!("{label} did not finish: {err}"));
        if !status.success() {
            let mut bytes = Vec::new();
            let _ = stderr
                .rewind()
                .and_then(|()| stderr.read_to_end(&mut bytes));
            panic!(
                "{label} exited with {status}; stderr tail: {}",
                lossy_tail(&bytes)
            );
        }
        status
    }
}

fn bounded_status_with_stderr(command: &mut Command, stderr: Stdio) -> io::Result<ExitStatus> {
    let debug = format!("{command:?}");
    isolate_process_group(command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()?;
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            kill_process_group(&mut child);
            let _ = child.wait();
            return Err(timeout_error(&debug, COMMAND_TIMEOUT, &[], &[]));
        }
        thread::sleep(POLL_STEP);
    }
}

fn isolate_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;

        command.process_group(0);
    }
}

fn kill_process_group(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;

        let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = child.kill();
}

fn drain_pipe<R>(mut pipe: R) -> thread::JoinHandle<Vec<u8>>
where
    R: Read + Send + 'static,
{
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
    })
}

fn join_pipe(handle: Option<thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

fn timeout_error(command: &str, timeout: Duration, stdout: &[u8], stderr: &[u8]) -> io::Error {
    let stdout = lossy_tail(stdout);
    let stderr = lossy_tail(stderr);
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "{command} did not finish within {timeout:?}; killed; stdout tail: {stdout:?}; stderr tail: {stderr:?}"
        ),
    )
}

fn lossy_tail(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(TIMEOUT_OUTPUT_CONTEXT_BYTES);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_session_env_pins_shell_and_drops_shell_startup_env() {
        let mut command = Command::new("sh");
        command.scrub_session_env();
        fn env_entry<'a>(cmd: &'a Command, key: &str) -> Option<Option<&'a std::ffi::OsStr>> {
            cmd.get_envs()
                .find_map(|(name, value)| (name == key).then_some(value))
        }
        assert_eq!(
            env_entry(&command, "SHELL"),
            Some(Some(std::ffi::OsStr::new("/bin/sh"))),
            "Command scrub must pin SHELL=/bin/sh",
        );
        for key in ["ENV", "BASH_ENV", "ZDOTDIR"] {
            assert_eq!(
                env_entry(&command, key),
                Some(None),
                "Command scrub must remove {key}",
            );
        }
        command.env("SHELL", "/custom/shell");
        assert_eq!(
            env_entry(&command, "SHELL"),
            Some(Some(std::ffi::OsStr::new("/custom/shell"))),
            "explicit SHELL after Command scrub must win",
        );

        let mut pty = portable_pty::CommandBuilder::new("sh");
        pty.env("SHELL", "/ambient/bash");
        pty.env("ENV", "/ambient/shrc");
        pty.env("BASH_ENV", "/ambient/bashrc");
        pty.env("ZDOTDIR", "/ambient/zsh");
        pty.scrub_session_env();
        assert_eq!(
            pty.get_env("SHELL"),
            Some(std::ffi::OsStr::new("/bin/sh")),
            "PTY scrub must pin SHELL=/bin/sh",
        );
        for key in ["ENV", "BASH_ENV", "ZDOTDIR"] {
            assert_eq!(pty.get_env(key), None, "PTY scrub must remove {key}");
        }
        pty.env("SHELL", "/custom/shell");
        assert_eq!(
            pty.get_env("SHELL"),
            Some(std::ffi::OsStr::new("/custom/shell")),
            "explicit SHELL after PTY scrub must win",
        );
    }

    /// `cargo xtask sandbox` cannot link the `rimz` crate, so it keeps its own
    /// copy of these keys; a new adapter home key must reach that list too.
    #[cfg(target_os = "linux")]
    #[test]
    fn xtask_sandbox_scrubs_every_provider_home_key() {
        let sandbox = include_str!("../../../../../xtask/src/sandbox.rs");
        let (_, list) = sandbox
            .split_once("const PROVIDER_HOME_ENV")
            .expect("PROVIDER_HOME_ENV in xtask/src/sandbox.rs");
        let (list, _) = list.split_once("];").expect("end of PROVIDER_HOME_ENV");
        for key in provider_home_keys() {
            assert!(
                list.contains(&format!("\"{key}\"")),
                "{key} missing from PROVIDER_HOME_ENV in xtask/src/sandbox.rs"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bounded_output_timeout_kills_reaps_and_keeps_both_output_streams() {
        let tempdir = tempfile::TempDir::new().expect("tempdir");
        let pid_file = tempdir.path().join("child.pid");
        let error = Command::new("sh")
            .args([
                "-c",
                "sleep 30 & child=$!; printf '%s' \"$child\" > \"$1\"; printf '%09000d' 0; printf 'rimz-%s-marker' stdout; printf '%09000d' 0 >&2; printf 'rimz-%s-marker' stderr >&2; wait \"$child\"",
                "sh",
            ])
            .arg(&pid_file)
            .bounded_output_within(Duration::from_secs(1))
            .expect_err("sleeping command should time out");

        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let message = error.to_string();
        assert!(message.contains("sh"), "missing command: {message}");
        assert!(message.contains("1s"), "missing budget: {message}");
        let (_, output_tails) = message
            .split_once("stdout tail: ")
            .expect("stdout tail label");
        let (stdout_tail, stderr_tail) = output_tails
            .split_once("; stderr tail: ")
            .expect("stderr tail label");
        assert!(stdout_tail.contains("rimz-stdout-marker"), "{message}");
        assert!(stderr_tail.contains("rimz-stderr-marker"), "{message}");
        assert!(
            message.len() < 18_000,
            "timeout diagnostics were not bounded: {} bytes",
            message.len(),
        );

        let pid = std::fs::read_to_string(&pid_file).expect("child pid");
        let child_proc = std::path::Path::new("/proc").join(pid.trim());
        let reap_deadline = Instant::now() + Duration::from_secs(5);
        while child_proc.exists() && Instant::now() < reap_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !child_proc.exists(),
            "timed-out descendant {pid} remained after process-group kill",
        );
    }
}
