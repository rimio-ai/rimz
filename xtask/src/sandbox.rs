//! Disposable host-state and multiplexer roots for tests and manual smoke runs.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;

mod join;
mod room;

pub(crate) const ROOM_RECORD: &str = "room.json";

#[derive(Serialize, Deserialize)]
pub(crate) struct RoomRecord {
    pub(crate) mux: String,
    pub(crate) session: String,
    #[serde(default)]
    pub(crate) workspace_id: String,
    pub(crate) worktree: PathBuf,
    pub(crate) repo: PathBuf,
    pub(crate) stub_dir: PathBuf,
    pub(crate) binary: PathBuf,
}

#[derive(Deserialize)]
struct Panes {
    tabs: Vec<Tab>,
}

#[derive(Deserialize)]
struct Tab {
    view_id: Option<String>,
    name: Option<String>,
    panes: Vec<Pane>,
}

#[derive(Deserialize)]
struct Pane {
    pane_id: String,
    kind: String,
    agent: Option<Agent>,
    pid: Option<u32>,
}

#[derive(Deserialize)]
struct Agent {
    handle: String,
}

impl RoomRecord {
    pub(crate) fn read(root: &Path) -> Result<Self> {
        let path = root.join(ROOM_RECORD);
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("decoding {}", path.display()))
    }

    pub(crate) fn write(root: &Path, record: &Self) -> Result<()> {
        let path = root.join(ROOM_RECORD);
        std::fs::write(&path, serde_json::to_vec_pretty(record)?)
            .with_context(|| format!("writing {}", path.display()))
    }
}

const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);
const REAPER_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const SANDBOX_PREFIX: &str = "rimz-sandbox-";
const REAPER_ARG: &str = "__sandbox-reaper";
const KEEP_MARKER: &str = "kept";

/// Seeded into a test sandbox's `HOME/.profile` (never a manual sandbox, which
/// runs real providers) so any real `/bin/sh` login shell under that HOME resets
/// `PATH` to a missing path on every host. Kept byte-identical to
/// `crates/rimz/tests/integration/common/env.rs::LOGIN_PROFILE`.
const LOGIN_PROFILE: &str = "PATH=/nonexistent/rimz-test-login-path\n";

/// One short-lived filesystem namespace for host-facing test processes.
///
/// XDG roots keep Zellij and RimZ state off the host, while `TMUX_TMPDIR`
/// keeps even a forgotten default `TmuxBackend` away from the user's server.
/// Every sandbox also replaces `HOME`, covering agent configs whose upstream
/// location does not follow XDG. The host's Rust toolchain homes are pinned
/// first, so a nested `cargo` whose launcher resolves rustup through `HOME`
/// still finds the host toolchain rather than the empty sandbox home.
///
/// Cleanup stops servers and processes, but leaves the tree when its `kept` marker file exists.
/// An independent keepalive reaper applies the same cleanup when the owner dies before `Drop`.
/// It runs in its own process group, so a group signal ending the owner leaves it to clean.
pub(crate) struct HostSandbox {
    root: PathBuf,
    env: BTreeMap<&'static str, PathBuf>,
    git_local_env: Option<Vec<String>>,
    toolchain: Vec<(&'static str, PathBuf)>,
    reaper: Option<SandboxReaper>,
}

impl HostSandbox {
    pub(crate) fn for_tests(workspace_root: &Path) -> Result<Self> {
        let git_local_env = git_local_env()?;
        let mut sandbox = Self::new()?;
        std::fs::write(
            sandbox.env["HOME"].join(".tmux.conf"),
            "set -g default-shell /bin/sh\n",
        )
        .context("writing sandbox tmux config")?;
        std::fs::write(sandbox.env["HOME"].join(".profile"), LOGIN_PROFILE)
            .context("writing sandbox login profile")?;
        sandbox.trust_workspace_for_git(workspace_root, &git_local_env)?;
        sandbox.git_local_env = Some(git_local_env);
        let skip_log = sandbox.root.join("skipped-tests");
        sandbox.env.insert(SKIP_LOG_ENV, skip_log);
        let missing_codex = sandbox.root.join("missing-codex");
        sandbox.env.insert(CODEX_BIN_ENV, missing_codex);
        sandbox.env.insert(PRICING_OFFLINE_ENV, PathBuf::from("1"));
        sandbox
            .env
            .insert(PRESSURE_ROOT_ENV, sandbox.root.join("missing-pressure"));
        for (unit_key, key) in [
            ("RIMZ_UNIT_TEST_RIMZ_HOME", "RIMZ_HOME"),
            ("RIMZ_UNIT_TEST_XDG_CONFIG_HOME", "XDG_CONFIG_HOME"),
            ("RIMZ_UNIT_TEST_XDG_DATA_HOME", "XDG_DATA_HOME"),
            ("RIMZ_UNIT_TEST_XDG_CACHE_HOME", "XDG_CACHE_HOME"),
            ("RIMZ_UNIT_TEST_XDG_STATE_HOME", "XDG_STATE_HOME"),
            ("RIMZ_UNIT_TEST_XDG_RUNTIME_DIR", "XDG_RUNTIME_DIR"),
        ] {
            // `sandbox_env` sets every production root key, so the index cannot miss.
            sandbox.env.insert(unit_key, sandbox.env[key].clone());
        }
        Ok(sandbox)
    }

    /// Test sandbox with one task-owned environment entry set and exempted from
    /// [`Self::removed_test_env`] for this invocation only.
    pub(crate) fn for_tests_with_env(
        workspace_root: &Path,
        key: &'static str,
        value: impl Into<PathBuf>,
    ) -> Result<Self> {
        let mut sandbox = Self::for_tests(workspace_root)?;
        sandbox.env.insert(key, value.into());
        Ok(sandbox)
    }

    /// The operator's report of the tests that self-skipped during this run,
    /// read from the records the integration harness appended under
    /// [`SKIP_LOG_ENV`]; `None` when no test skipped.
    pub(crate) fn skip_report(&self) -> Option<String> {
        let records = std::fs::read_to_string(self.env.get(SKIP_LOG_ENV)?).ok()?;
        skip_report(&records)
    }

    /// The `--deny-skips` refusal for this run: the self-skipped tests whose
    /// reason `allowed` does not list, then the fix. `None` when every skip is
    /// allowed.
    pub(crate) fn denied_skips(&self, allowed: &AllowedSkips) -> Option<String> {
        let records = std::fs::read_to_string(self.env.get(SKIP_LOG_ENV)?).ok()?;
        denied_skips(&records, allowed)
    }

    fn for_manual_command() -> Result<Self> {
        Self::new()
    }

    fn keep(&self, report: &str) -> Result<()> {
        crate::files::write_atomically(&self.root.join(KEEP_MARKER), report.as_bytes())
    }

    pub(crate) fn new() -> Result<Self> {
        let root: TempDir = tempfile::Builder::new()
            .prefix(SANDBOX_PREFIX)
            .tempdir_in("/tmp")
            .context("creating short test sandbox")?;
        let env = sandbox_env(root.path());
        for path in env.values() {
            std::fs::create_dir_all(path)
                .with_context(|| format!("creating sandbox directory {}", path.display()))?;
        }
        std::fs::write(
            env["ZELLIJ_CONFIG_DIR"].join("config.kdl"),
            "show_startup_tips false\nshow_release_notes false\n",
        )
        .context("writing sandbox Zellij config")?;
        std::fs::write(env["HOME"].join(".zshrc"), "").context("writing sandbox zsh config")?;
        let reaper = SandboxReaper::spawn(root.path())?;
        let toolchain = toolchain_env(|key| std::env::var_os(key));
        Ok(Self {
            root: root.keep(),
            env,
            git_local_env: None,
            toolchain,
            reaper,
        })
    }

    fn trust_workspace_for_git(
        &self,
        workspace_root: &Path,
        git_local_env: &[String],
    ) -> Result<()> {
        let config = self.env["HOME"].join(".gitconfig");
        let mut command = Command::new("git");
        for key in git_local_env {
            command.env_remove(key);
        }
        let output = command
            .arg("config")
            .arg("--file")
            .arg(&config)
            .args(["--add", "safe.directory"])
            .arg(workspace_root)
            .output()
            .context("creating sandbox Git configuration")?;
        if !output.status.success() {
            bail!(
                "creating sandbox Git configuration failed with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(())
    }

    pub(crate) fn command_env(&self) -> Vec<(&'static str, PathBuf)> {
        self.toolchain
            .iter()
            .cloned()
            .chain(self.env.iter().map(|(key, value)| (*key, value.clone())))
            .collect()
    }

    /// Keys a test run drops from the inherited environment: `NO_COLOR`,
    /// `INVOCATION_ID` (the sandbox replaces `XDG_RUNTIME_DIR` with a busless
    /// directory), every ambient room session key (see [`session_key`]), shell
    /// startup file keys (`ENV`, `BASH_ENV`, `ZDOTDIR`), and git's
    /// repository-local variables. This keeps fixture git out of the caller's
    /// repository under `git rebase --exec`, keeps in-process tests off the
    /// supervised branch selected by an ambient `RIMZ_RUN_ID` or identity pin,
    /// and stops in-process mux panes from sourcing host shell startup files.
    /// Keys the sandbox sets itself, build-script inputs, and test overrides
    /// survive: removals apply after the sandbox env, and dropping a build
    /// input would change the binary.
    pub(crate) fn removed_test_env(&self) -> Result<Vec<String>> {
        let local = match &self.git_local_env {
            Some(local) => local.clone(),
            None => git_local_env()?,
        };
        Ok(test_removed_env(
            std::env::vars_os().map(|(key, _)| key),
            &self.env,
            &local,
        ))
    }

    fn apply_to(&self, command: &mut Command, scrub_session: bool) {
        command.envs(self.toolchain.iter().map(|(key, value)| (key, value)));
        apply_env(command, &self.env, scrub_session);
    }

    pub(crate) fn root_path(&self) -> &Path {
        &self.root
    }

    pub(crate) fn env_map(&self) -> &BTreeMap<&'static str, PathBuf> {
        &self.env
    }

    #[cfg(test)]
    fn root(&self) -> &Path {
        &self.root
    }
}

/// The file a test sandbox names for skip records, one
/// `<test name>\t<reason>\n` line per self-skip, appended by the integration
/// harness's skip helper (`crates/rimz/tests/integration/common/skip.rs`).
const SKIP_LOG_ENV: &str = "RIMZ_TEST_SKIP_LOG";

/// The codex binary override a test sandbox points at a path it never creates,
/// so a test process and every session it births in-process read codex as not
/// installed. The integration scrub sets the same default on each command it
/// builds (`crates/rimz/tests/integration/common/command.rs`); this export
/// covers the births that build no command. Offline pricing and missing
/// pressure below pin the other host inputs on those paths too.
const CODEX_BIN_ENV: &str = "RIMZ_CODEX_BIN";

/// The pricing switch a test sandbox turns on, so a test process and every
/// spending walk it runs in-process fetch no live price list. The integration
/// scrub sets the same default on each command it builds; a manual sandbox
/// leaves it unset, so a live check keeps real pricing and pressure.
const PRICING_OFFLINE_ENV: &str = "RIMZ_PRICING_OFFLINE";

/// A missing PSI root keeps test processes and their children independent of
/// host load. The integration scrub sets the same default on each command;
/// manual sandboxes leave it unset for live checks or an explicit fixture root.
const PRESSURE_ROOT_ENV: &str = "RIMZ_TEST_PRESSURE_ROOT";

/// Regeneration switch passed only by `cargo xtask support-report` in its own
/// sandbox env; plain `test` and `gate` sandboxes scrub any ambient value.
pub(crate) const SUPPORT_REPORT_ENV: &str = "RIMZ_SUPPORT_REPORT";
pub(crate) const SAMPLE_TRIM_ENV: &str = "RIMZ_SAMPLE_TRIM";
pub(crate) const SUPPORT_DIFF_ENV: &str = "RIMZ_SUPPORT_DIFF";
pub(crate) const CAPTURE_FINALIZE_ENV: &str = "RIMZ_CAPTURE_FINALIZE";

const SKIP_NAMES_SHOWN: usize = 5;

/// Each distinct test with its reason; a test nextest retried appends its
/// record again and still counts once.
fn skipped_tests(records: &str) -> BTreeMap<&str, &str> {
    records
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .collect()
}

fn skip_report(records: &str) -> Option<String> {
    let tests = skipped_tests(records);
    if tests.is_empty() {
        return None;
    }
    let plural = if tests.len() == 1 { "" } else { "s" };
    Some(format!(
        "self-skipped {} test{plural}:{}",
        tests.len(),
        reason_lines(tests, SKIP_NAMES_SHOWN)
    ))
}

/// One line per reason: its test count, then up to `names_shown` test names.
/// `skips` yields `(test, reason)` pairs in test order.
fn reason_lines<'a>(
    skips: impl IntoIterator<Item = (&'a str, &'a str)>,
    names_shown: usize,
) -> String {
    let mut by_reason: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, reason) in skips {
        by_reason.entry(reason).or_default().push(name);
    }
    let mut lines = String::new();
    for (reason, names) in by_reason {
        let shown = names[..names.len().min(names_shown)].join(", ");
        let more = match names.len().saturating_sub(names_shown) {
            0 => String::new(),
            more => format!(", +{more} more"),
        };
        lines.push_str(&format!("\n  {reason} ({}): {shown}{more}", names.len()));
    }
    lines
}

/// The allow-list a `cargo xtask test --deny-skips` run reads, relative to the
/// workspace root.
const ALLOWED_SKIPS_FILE: &str = ".config/allowed-test-skips.txt";

/// The self-skip reasons a `--deny-skips` run tolerates: one entry per line of
/// [`ALLOWED_SKIPS_FILE`], matching every recorded reason that starts with it.
pub(crate) struct AllowedSkips(Vec<String>);

impl AllowedSkips {
    pub(crate) fn load(workspace_root: &Path) -> Result<Self> {
        let path = workspace_root.join(ALLOWED_SKIPS_FILE);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading the --deny-skips allow-list {}", path.display()))?;
        Ok(Self::parse(&text))
    }

    fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(str::to_owned)
                .collect(),
        )
    }

    fn allows(&self, reason: &str) -> bool {
        self.0.iter().any(|entry| reason.starts_with(entry))
    }
}

/// Every offending test is named: the refusal is what CI acts on. Each
/// recorded reason is judged on its own, since a test can record several (a
/// partial skip, a retry that skips differently) and an allowed one must not
/// stand in for an unlisted one.
fn denied_skips(records: &str, allowed: &AllowedSkips) -> Option<String> {
    let denied: BTreeSet<(&str, &str)> = records
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(_, reason)| !allowed.allows(reason))
        .collect();
    let tests = denied.iter().map(|(name, _)| name).collect::<BTreeSet<_>>();
    if tests.is_empty() {
        return None;
    }
    let plural = if tests.len() == 1 { "" } else { "s" };
    Some(format!(
        "--deny-skips: {} test{plural} self-skipped for a reason {ALLOWED_SKIPS_FILE} does not list:{}\n\
         install the missing capability in ci/Dockerfile, or add the reason to {ALLOWED_SKIPS_FILE}",
        tests.len(),
        reason_lines(denied.iter().copied(), usize::MAX),
    ))
}

fn sandbox_env(root: &Path) -> BTreeMap<&'static str, PathBuf> {
    BTreeMap::from([
        ("HOME", root.join("home")),
        ("RIMZ_HOME", root.join("home").join(".rimz")),
        ("TMUX_TMPDIR", root.join("tmux")),
        ("XDG_CACHE_HOME", root.join("cache")),
        ("XDG_CONFIG_HOME", root.join("config")),
        ("XDG_DATA_HOME", root.join("data")),
        ("XDG_RUNTIME_DIR", root.join("runtime")),
        ("XDG_STATE_HOME", root.join("state")),
        ("TMPDIR", root.join("tmp")),
        ("ZELLIJ_CONFIG_DIR", root.join("config").join("zellij")),
    ])
}

/// The host's Rust toolchain homes, resolved before the sandbox replaces
/// `HOME`: an unset `CARGO_HOME` or `RUSTUP_HOME` takes rustup's default
/// under the host `HOME`. A key already set passes through inherited, so it
/// is not repeated here; with no host `HOME` there is nothing to resolve.
fn toolchain_env(
    host: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Vec<(&'static str, PathBuf)> {
    let set = |key: &str| host(key).is_some_and(|value| !value.is_empty());
    let Some(home) = host("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")]
        .into_iter()
        .filter(|(key, _)| !set(key))
        .map(|(key, dir)| (key, home.join(dir)))
        .collect()
}

impl Drop for HostSandbox {
    fn drop(&mut self) {
        if self.reaper.take().is_some_and(SandboxReaper::finish) {
            return;
        }
        cleanup_sandbox(&self.root, &self.env);
    }
}

struct SandboxReaper {
    child: Child,
    keepalive: ChildStdin,
}

impl SandboxReaper {
    #[cfg(not(test))]
    fn spawn(root: &Path) -> Result<Option<Self>> {
        let mut command = Command::new(self_executable()?);
        command.arg(REAPER_ARG).arg(root);
        Self::start(&mut command).map(Some)
    }

    #[cfg_attr(
        all(test, not(target_os = "linux")),
        expect(dead_code, reason = "the real reaper role test relies on Linux /proc")
    )]
    fn start(command: &mut Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .context("starting sandbox cleanup reaper")?;
        let keepalive = child
            .stdin
            .take()
            .context("sandbox cleanup reaper has no keepalive pipe")?;
        Ok(Self { child, keepalive })
    }

    #[cfg(test)]
    fn spawn(root: &Path) -> Result<Option<Self>> {
        validate_sandbox_root(root)?;
        Ok(None)
    }

    fn finish(self) -> bool {
        let Self {
            mut child,
            keepalive,
        } = self;
        drop(keepalive);
        let deadline = Instant::now() + REAPER_WAIT_TIMEOUT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(10));
                }
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }
}

/// The running xtask image, for a helper that re-enters it at a hidden argument.
pub(crate) fn self_executable() -> Result<PathBuf> {
    // A build that relinks xtask while this process runs unlinks the path `current_exe`
    // reads back (`/proc/self/exe` then names `… (deleted)`), and spawning that path fails
    // with ENOENT. On Linux the magic link itself still execs the running image.
    if cfg!(target_os = "linux") {
        return Ok(PathBuf::from("/proc/self/exe"));
    }
    std::env::current_exe().context("resolving the xtask executable")
}

pub(crate) fn run_reaper_mode(args: &[String]) -> Result<bool> {
    if args.first().is_none_or(|arg| arg != REAPER_ARG) {
        return Ok(false);
    }
    let [_, root] = args else {
        bail!("{REAPER_ARG} requires exactly one sandbox root");
    };
    reap_on_eof(Path::new(root))?;
    Ok(true)
}

fn reap_on_eof(root: &Path) -> Result<()> {
    validate_sandbox_root(root)?;
    let mut buffer = [0_u8; 64];
    let mut input = std::io::stdin().lock();
    while input
        .read(&mut buffer)
        .context("reading reaper keepalive")?
        != 0
    {}
    cleanup_sandbox(root, &sandbox_env(root));
    Ok(())
}

fn validate_sandbox_root(root: &Path) -> Result<()> {
    let suffix = root
        .parent()
        .filter(|parent| *parent == Path::new("/tmp"))
        .and_then(|_| root.file_name())
        .and_then(OsStr::to_str)
        .and_then(|name| name.strip_prefix(SANDBOX_PREFIX))
        .filter(|suffix| {
            suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
    if suffix.is_none() {
        bail!(
            "sandbox reaper refuses root outside /tmp/{SANDBOX_PREFIX}<six alphanumeric characters>"
        );
    }
    Ok(())
}

fn apply_env(command: &mut Command, env: &BTreeMap<&'static str, PathBuf>, scrub_session: bool) {
    if scrub_session {
        for (key, _) in std::env::vars_os() {
            if session_key(&key) {
                command.env_remove(key);
            }
        }
    }
    if env.contains_key("XDG_RUNTIME_DIR") {
        // `XDG_RUNTIME_DIR` points at the sandbox runtime directory (no user D-Bus
        // socket), so an inherited systemd `INVOCATION_ID` would mislead `rimz loop tick`
        // into probing `systemd-run --user` against a busless runtime root.
        command.env_remove("INVOCATION_ID");
    }
    command.envs(env);
}

fn cleanup_sandbox(root: &Path, env: &BTreeMap<&'static str, PathBuf>) {
    let tmux_started =
        std::fs::read_dir(&env["TMUX_TMPDIR"]).is_ok_and(|mut entries| entries.next().is_some());
    if tmux_started {
        let mut command = Command::new("tmux");
        apply_env(&mut command, env, true);
        command.arg("kill-server");
        reap_bounded(command);
    }

    if env["XDG_RUNTIME_DIR"].join("zellij").exists() {
        let mut command = Command::new("zellij");
        apply_env(&mut command, env, true);
        command.args(["kill-all-sessions", "--yes"]);
        reap_bounded(command);
    }

    reap_sandbox_processes(root);
    if !root.join(KEEP_MARKER).is_file() {
        remove_tree_bounded(root);
    }
}

/// Provider home and state locations the adapters resolve ahead of `HOME`. An
/// agent on a named account runs with, say, `CODEX_HOME` pointing at that
/// account, so a sandboxed command that inherited it would install hooks in and
/// start agents against the real account rather than the sandbox `HOME`. This
/// mirrors the integration harness's scrub (each adapter's
/// `config_home_env_keys` and `shared_database_home_env_key` plus
/// `PROVIDER_SIDECAR_KEYS` in
/// `crates/rimz/tests/integration/common/command.rs`); xtask does not link the
/// `rimz` crate, so a new adapter home key is added here by hand.
const PROVIDER_HOME_ENV: [&str; 23] = [
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "COPILOT_HOME",
    "DSH_HOME",
    "GROK_HOME",
    "HERMES_HOME",
    "KIMI_CODE_HOME",
    "KIRO_HOME",
    "MINIMAX_DATA_DIR",
    "MAVIS_DATA_DIR",
    "PI_CODING_AGENT_DIR",
    "QWEN_HOME",
    "QODER_CONFIG_DIR",
    "CODEX_SQLITE_HOME",
    "COPILOT_OTEL_FILE_EXPORTER_PATH",
    "GROK_AUTH_PATH",
    "PI_AGENT_DIR",
    "PI_CODING_AGENT_SESSION_DIR",
    "QWEN_CODE_SYSTEM_DEFAULTS_PATH",
    "QWEN_CODE_SYSTEM_SETTINGS_PATH",
    "QWEN_RUNTIME_DIR",
    "RIMZ_ANTIGRAVITY_HOME",
    "RIMZ_ANTIGRAVITY_LOGIN_HOME",
];

fn session_key(key: &OsStr) -> bool {
    let key = key.to_string_lossy();
    key.starts_with("RIMZ_")
        || key.starts_with("TMUX")
        || key.starts_with("ZELLIJ")
        || PROVIDER_HOME_ENV.contains(&key.as_ref())
}

/// `crates/rimz/build.rs` inputs that share the `RIMZ_` prefix with room
/// session keys but configure the build rather than the session.
const BUILD_INPUT_ENV: [&str; 4] = [
    "RIMZ_PRICING_JSON_PATH",
    "RIMZ_EMBED_PRESENCE_PLUGIN",
    "RIMZ_BUILD_PROFILE_OVERRIDE",
    "RIMZ_BUILD_VERSION_OVERRIDE",
];

/// Test-suite knobs that share the `RIMZ_` prefix but tune the tests, never a
/// room session: the park budget and the live web tier's Chromium override.
const TEST_INPUT_ENV: [&str; 2] = ["RIMZ_TEST_PARK_BUDGET_MIB", "RIMZ_TEST_BROWSER"];

/// Shell startup overrides a test run drops so in-process mux servers and their
/// `/bin/sh` login panes never source the host's shell profiles. Kept outside
/// [`session_key`] so a manual sandbox preserves the caller's startup files.
const SHELL_STARTUP_ENV: [&str; 3] = ["ENV", "BASH_ENV", "ZDOTDIR"];

pub(crate) fn git_local_env() -> Result<Vec<String>> {
    let output = Command::new("git")
        .args(["rev-parse", "--local-env-vars"])
        .output()
        .context("running `git rev-parse --local-env-vars`")?;
    if !output.status.success() {
        bail!(
            "`git rev-parse --local-env-vars` failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)
        .context("decoding `git rev-parse --local-env-vars`")?
        .lines()
        .map(str::to_owned)
        .collect())
}

fn test_removed_env(
    ambient: impl Iterator<Item = std::ffi::OsString>,
    sandbox: &BTreeMap<&'static str, PathBuf>,
    git_local_env: &[String],
) -> Vec<String> {
    let mut removed = vec!["NO_COLOR".to_owned(), "INVOCATION_ID".to_owned()];
    removed.extend(
        ambient
            .filter_map(|key| key.into_string().ok())
            .filter(|key| {
                session_key(OsStr::new(key))
                    || SHELL_STARTUP_ENV.contains(&key.as_str())
                    || git_local_env.contains(key)
            })
            .filter(|key| {
                !sandbox.contains_key(key.as_str())
                    && !BUILD_INPUT_ENV.contains(&key.as_str())
                    && !TEST_INPUT_ENV.contains(&key.as_str())
            }),
    );
    removed
}

fn reap_bounded(mut command: Command) {
    let Ok(mut child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + CLEANUP_TIMEOUT;
    loop {
        if child.try_wait().is_ok_and(|status| status.is_some()) {
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
fn reap_sandbox_processes(root: &Path) {
    let pids = sandbox_processes(root);
    if pids.is_empty() {
        return;
    }
    signal_processes(rustix::process::Signal::TERM, &pids);
    let deadline = Instant::now() + CLEANUP_TIMEOUT;
    loop {
        let remaining = sandbox_processes(root);
        if remaining.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            signal_processes(rustix::process::Signal::KILL, &remaining);
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(target_os = "linux"))]
fn reap_sandbox_processes(_root: &Path) {
    // Explicit tmux and Zellij cleanup remains cross-platform; sweeping an
    // arbitrary leaked child by its environment relies on Linux `/proc`.
}

/// Processes other than this one whose readable environment names the sandbox root.
///
/// A process whose `/proc/<pid>/environ` reads empty or fails is left out, so a child spawned
/// an instant earlier, before its exec published the environment, may be missing; a caller
/// that spawns and then reaps waits until the child is listed before starting the reap. An
/// exited process left as a zombie reads empty too, which is what lets `reap_sandbox_processes`
/// end its rescans once every signalled process has exited. The other reaper,
/// `rimz::testkit::sandbox::sandbox_processes`, finds processes by the same `/proc/<pid>/environ`
/// match, so a race fix here checks that one's tests for the same read.
#[cfg(target_os = "linux")]
fn sandbox_processes(root: &Path) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_string_lossy().parse::<u32>().ok())
        .filter(|pid| *pid != std::process::id())
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .is_ok_and(|environment| environment_mentions_root(&environment, root))
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn environment_mentions_root(environment: &[u8], root: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;

    let root = root.as_os_str().as_bytes();
    environment.split(|byte| *byte == 0).any(|entry| {
        let Some(separator) = entry.iter().position(|byte| *byte == b'=') else {
            return false;
        };
        let value = &entry[separator + 1..];
        value == root
            || value
                .strip_prefix(root)
                .is_some_and(|suffix| suffix.first() == Some(&b'/'))
    })
}

#[cfg(target_os = "linux")]
fn signal_processes(signal: rustix::process::Signal, pids: &[u32]) {
    use rustix::process::{Pid, kill_process};

    for &pid in pids {
        let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
            continue;
        };
        let _ = kill_process(pid, signal);
    }
}

fn remove_tree_bounded(root: &Path) {
    let deadline = Instant::now() + CLEANUP_TIMEOUT;
    loop {
        match std::fs::remove_dir_all(root) {
            Ok(()) => return,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if Instant::now() >= deadline => return,
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

const DEV_BINARY_MISSING: &str =
    "development rimz missing; run cargo build -p rimz --bin rimz --features testkit";

/// Where `cargo build` puts this checkout's development `rimz`.
fn build_dir(workspace: &Path) -> PathBuf {
    crate::files::target_dir(workspace).join("debug")
}

/// Run an arbitrary contributor command with disposable HOME, XDG, tmux, and
/// Zellij roots. The command inherits terminal I/O and runs from the workspace
/// root, with the checkout's build directory first on `PATH`, so a bare `rimz`
/// is this checkout's build rather than the installed release.
pub(crate) fn run(root: &Path, args: &[String]) -> Result<()> {
    let args = match args.first().map(String::as_str) {
        Some("in") => return join::run(root, &args[1..]),
        Some("room") => return room::run(root, &args[1..]),
        Some("--") => &args[1..],
        _ => args,
    };
    let mut command = manual_command(root, &build_dir(root), args)?;
    let sandbox = HostSandbox::for_manual_command()?;
    sandbox.apply_to(&mut command, true);
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .with_context(|| format!("running sandboxed command `{program}`"))?;
    if !status.success() {
        bail!("sandboxed command `{program}` exited with {status}");
    }
    Ok(())
}

fn manual_command(root: &Path, build_dir: &Path, args: &[String]) -> Result<Command> {
    let Some((program, program_args)) = args.split_first() else {
        bail!(
            "sandbox requires a command; for example: cargo xtask sandbox -- rimz --zellij doctor"
        );
    };
    if program == "rimz" && !build_dir.join("rimz").is_file() {
        bail!(
            "{DEV_BINARY_MISSING}; `rimz` in the sandbox resolves to {}",
            build_dir.join("rimz").display()
        );
    }
    let program = Path::new(program);
    let program = if program.is_relative() && program.components().count() > 1 {
        root.join(program)
    } else {
        program.to_path_buf()
    };
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(build_dir.to_path_buf()).chain(std::env::split_paths(&inherited)),
    )
    .context("prepending the build directory to PATH")?;
    let mut command = Command::new(program);
    command
        .args(program_args)
        .current_dir(root)
        .env("PATH", path);
    Ok(command)
}

#[cfg(test)]
mod tests;
