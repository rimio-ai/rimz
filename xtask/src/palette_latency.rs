//! Repeatable PTY latency probe for `rimz palette` against an isolated seeded room.
//!
//! Spawns one isolated home and private tmux room (reusing [`crate::sandbox::HostSandbox`] and its
//! keepalive reaper), seeds ~40 agent definitions and 31 live cards (or copies a definitions home
//! via `--seed-from`), then times spawn to first complete frame across `cards`, `commands`, and
//! `new` by default (plus `--mode keys`) for each `--bin`. Answers `ESC[6n` if emitted so
//! baseline binaries can be compared on the same seeded room without stalling.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use nix::pty::{Winsize, openpty};
use serde::Serialize;

use crate::sandbox::{self, HostSandbox};

const PTY_EXEC_ARG: &str = "__palette-pty-exec";

const DEFAULT_RUNS: usize = 10;
const DEFAULT_PROFILES: usize = 40;
const DEFAULT_CARDS: usize = 31;
const DEFAULT_COLS: u16 = 100;
const DEFAULT_ROWS: u16 = 30;
const DEFAULT_PAUSE_MS: u64 = 200;
const MIN_COLS: u16 = 32;
const MIN_ROWS: u16 = 8;
const SYNTHETIC_SKILLS: usize = 8;
const FRAME_TIMEOUT: Duration = Duration::from_secs(15);
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(15);
const PUBLISH_NUDGE_AFTER: Duration = Duration::from_secs(2);
const CPR_QUERY: &[u8] = b"\x1b[6n";
const CPR_REPLY: &[u8] = b"\x1b[1;1R";
const ALT_SCREEN_SEQ: &[u8] = b"\x1b[?1049h";
const READY_GO: &[u8; 1] = b"1";
const SIDEBAR_CHROME_TITLE: &str = "rimz-sidebar";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum ProbeMode {
    Cards,
    Commands,
    New,
    Keys,
}

impl ProbeMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Cards => "cards",
            Self::Commands => "commands",
            Self::New => "new",
            Self::Keys => "keys",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "cards" => Ok(Self::Cards),
            "commands" => Ok(Self::Commands),
            "new" => Ok(Self::New),
            "keys" => Ok(Self::Keys),
            other => {
                bail!("unknown palette mode `{other}`; expected cards, commands, new, or keys")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProbeConfig {
    bins: Vec<PathBuf>,
    runs: usize,
    modes: Vec<ProbeMode>,
    profiles: usize,
    cards: usize,
    seed_from: Option<PathBuf>,
    cols: u16,
    rows: u16,
    pause_ms: u64,
    json: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
struct Stats {
    median_ms: f64,
    p90_ms: f64,
    min_ms: f64,
    max_ms: f64,
}

#[derive(Clone, Debug, Serialize)]
struct BinaryIdentity {
    label: String,
    path: String,
    version: String,
    size_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
struct RunSample {
    run: usize,
    first_byte_ms: Option<f64>,
    alt_screen_ms: Option<f64>,
    cpr_ms: Option<f64>,
    frame_ms: f64,
    ready_ms: Option<f64>,
    exit_ms: f64,
    cpr_count: usize,
}

#[derive(Clone, Debug, Serialize)]
struct ModeSummary {
    binary: String,
    mode: ProbeMode,
    runs: usize,
    alt_screen: Option<Stats>,
    frame: Stats,
    ready: Option<Stats>,
    cpr_total: usize,
    samples: Vec<RunSample>,
}

#[derive(Clone, Debug, Serialize)]
struct FixtureSummary {
    seed: String,
    profiles_requested: usize,
    profiles_loaded: Option<usize>,
    cards: usize,
    cols: u16,
    rows: u16,
    runs: usize,
    pause_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
struct ProbeReport {
    load_before: String,
    load_after: String,
    fixture: FixtureSummary,
    binaries: Vec<BinaryIdentity>,
    results: Vec<ModeSummary>,
}

struct TmuxServerGuard {
    sock: PathBuf,
    env: BTreeMap<String, String>,
}

fn probe_command(program: impl AsRef<std::ffi::OsStr>, env: &BTreeMap<String, String>) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    command.envs(env);
    command.stdin(Stdio::null());
    command
}

impl Drop for TmuxServerGuard {
    fn drop(&mut self) {
        let mut command = probe_command("tmux", &self.env);
        command
            .arg("-S")
            .arg(&self.sock)
            .arg("kill-server")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let Ok(mut child) = command.spawn() else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if child.try_wait().is_ok_and(|status| status.is_some()) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

pub(crate) fn run_pty_exec_mode(args: &[String]) -> Result<bool> {
    if args.first().is_none_or(|arg| arg != PTY_EXEC_ARG) {
        return Ok(false);
    }
    let Some((ready_sock, rest)) = args.get(1..).and_then(|tail| tail.split_first()) else {
        bail!("{PTY_EXEC_ARG} requires <ready-sock> <program> [args...]");
    };
    let Some((program, program_args)) = rest.split_first() else {
        bail!("{PTY_EXEC_ARG} requires <program> after <ready-sock>");
    };
    rustix::process::setsid().context("creating PTY session for palette-latency")?;
    rustix::process::ioctl_tiocsctty(std::io::stdin())
        .context("attaching PTY slave as controlling terminal")?;
    wait_for_parent_release(Path::new(ready_sock))?;
    let err = Command::new(program).args(program_args).exec();
    Err(err).with_context(|| format!("exec `{program}`"))
}

/// Connects to the parent's ready listener and waits for the release byte after the parent stamps
/// `t0`, so a late-scheduled parent cannot shorten the measurement by stamping after `exec()`.
fn wait_for_parent_release(ready_sock: &Path) -> Result<()> {
    let mut stream = UnixStream::connect(ready_sock)
        .with_context(|| format!("connecting to ready socket {}", ready_sock.display()))?;
    let mut go = [0u8; 1];
    stream
        .read_exact(&mut go)
        .context("waiting for parent release byte")?;
    Ok(())
}

/// Waits for the child to connect on `listener`, stamps `t0`, then sends the release byte so
/// `exec()` starts strictly at or after `t0`.
fn release_ready_child(
    listener: &UnixListener,
    mut child_exited: impl FnMut() -> Result<Option<ExitStatus>>,
    timeout: Duration,
) -> Result<Instant> {
    listener
        .set_nonblocking(true)
        .context("marking ready listener nonblocking")?;
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let t0 = Instant::now();
                stream
                    .write_all(READY_GO)
                    .context("writing child release byte")?;
                return Ok(t0);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if let Some(status) = child_exited()? {
                    bail!("helper exited ({status:?}) before signalling ready");
                }
                if Instant::now() >= deadline {
                    bail!("timed out waiting for helper ready handshake");
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(err) => return Err(err).context("accepting child ready connection"),
        }
    }
}

pub(crate) fn run(root: &Path, args: &[String]) -> Result<()> {
    let config = parse_config(root, args)?;
    let sandbox = HostSandbox::new()?;
    let env = build_probe_env(&sandbox)?;

    let mut binaries = Vec::with_capacity(config.bins.len());
    for (idx, bin) in config.bins.iter().enumerate() {
        binaries.push(inspect_binary(bin, idx, config.bins.len(), &env)?);
    }

    let rimz_home = &sandbox.env_map()["RIMZ_HOME"];
    let seed_label = match &config.seed_from {
        Some(source) => {
            copy_seeded_home(source, rimz_home)?;
            format!("copied from {}", source.display())
        }
        None => {
            seed_synthetic_home(rimz_home, config.profiles)?;
            format!(
                "synthetic ({} profiles, {SYNTHETIC_SKILLS} skills)",
                config.profiles
            )
        }
    };

    let repo = sandbox.root_path().join("repo");
    init_fixture_repo(&repo, &env)?;

    let setup_bin = &config.bins[0];
    let _tmux_guard = start_seeded_room(setup_bin, &repo, config.cards, &sandbox, &env)?;
    let profiles_loaded = count_loaded_profiles(setup_bin, &repo, &env);

    let load_before = read_loadavg();
    let mut results = Vec::with_capacity(config.bins.len() * config.modes.len());
    for (bin, identity) in config.bins.iter().zip(&binaries) {
        for &mode in &config.modes {
            let mut samples = Vec::with_capacity(config.runs);
            for run_idx in 0..config.runs {
                if run_idx > 0 && config.pause_ms > 0 {
                    thread::sleep(Duration::from_millis(config.pause_ms));
                }
                let sample = time_one_run(
                    bin,
                    mode,
                    &repo,
                    sandbox.root_path(),
                    &env,
                    &config,
                    run_idx + 1,
                )?;
                samples.push(sample);
            }
            let frame_values: Vec<f64> = samples.iter().map(|sample| sample.frame_ms).collect();
            let ready_values: Vec<f64> = samples
                .iter()
                .filter_map(|sample| sample.ready_ms)
                .collect();
            let alt_values: Vec<f64> = samples
                .iter()
                .filter_map(|sample| sample.alt_screen_ms)
                .collect();
            let cpr_total = samples.iter().map(|sample| sample.cpr_count).sum();
            results.push(ModeSummary {
                binary: identity.label.clone(),
                mode,
                runs: samples.len(),
                alt_screen: (!alt_values.is_empty())
                    .then(|| summarize_ms(&alt_values))
                    .transpose()?,
                frame: summarize_ms(&frame_values)?,
                ready: (!ready_values.is_empty())
                    .then(|| summarize_ms(&ready_values))
                    .transpose()?,
                cpr_total,
                samples,
            });
        }
    }
    let load_after = read_loadavg();

    let report = ProbeReport {
        load_before,
        load_after,
        fixture: FixtureSummary {
            seed: seed_label,
            profiles_requested: config.profiles,
            profiles_loaded,
            cards: config.cards,
            cols: config.cols,
            rows: config.rows,
            runs: config.runs,
            pause_ms: config.pause_ms,
        },
        binaries,
        results,
    };
    print_report(&report, config.json)
}

fn parse_config(root: &Path, args: &[String]) -> Result<ProbeConfig> {
    let mut bins = Vec::new();
    let mut runs = DEFAULT_RUNS;
    let mut modes = Vec::new();
    let mut profiles = DEFAULT_PROFILES;
    let mut cards = DEFAULT_CARDS;
    let mut seed_from = None;
    let mut cols = DEFAULT_COLS;
    let mut rows = DEFAULT_ROWS;
    let mut pause_ms = DEFAULT_PAUSE_MS;
    let mut json = false;

    let mut idx = 0;
    while idx < args.len() {
        let arg = args[idx].as_str();
        let next = |idx: &mut usize, flag: &str| -> Result<&str> {
            *idx += 1;
            args.get(*idx)
                .map(String::as_str)
                .with_context(|| format!("{flag} requires a value"))
        };
        match arg {
            "--bin" => {
                let raw = next(&mut idx, "--bin")?;
                bins.push(resolve_path(root, Path::new(raw)));
            }
            "--runs" | "-n" => runs = parse_flag(arg, next(&mut idx, arg)?, Some(1))?,
            "--mode" => {
                let raw = next(&mut idx, "--mode")?;
                modes.push(ProbeMode::parse(raw)?);
            }
            "--modes" => {
                let raw = next(&mut idx, "--modes")?;
                for part in raw.split(',').filter(|part| !part.is_empty()) {
                    modes.push(ProbeMode::parse(part.trim())?);
                }
            }
            "--profiles" => {
                profiles = parse_flag("--profiles", next(&mut idx, "--profiles")?, None)?;
            }
            "--cards" => {
                cards = parse_flag("--cards", next(&mut idx, "--cards")?, Some(1))?;
            }
            "--seed-from" => {
                let raw = next(&mut idx, "--seed-from")?;
                seed_from = Some(resolve_path(root, Path::new(raw)));
            }
            "--cols" => {
                cols = parse_flag("--cols", next(&mut idx, "--cols")?, Some(MIN_COLS))?;
            }
            "--rows" => {
                rows = parse_flag("--rows", next(&mut idx, "--rows")?, Some(MIN_ROWS))?;
            }
            "--pause-ms" => {
                pause_ms = parse_flag("--pause-ms", next(&mut idx, "--pause-ms")?, None)?;
            }
            "--json" => json = true,
            other => {
                bail!(
                    "unknown palette-latency argument `{other}`; run `cargo xtask palette-latency --help`"
                );
            }
        }
        idx += 1;
    }

    if bins.is_empty() {
        bins.push(root.join("target/release/rimz"));
    }
    if modes.is_empty() {
        modes = vec![ProbeMode::Cards, ProbeMode::Commands, ProbeMode::New];
    }

    Ok(ProbeConfig {
        bins,
        runs,
        modes,
        profiles,
        cards,
        seed_from,
        cols,
        rows,
        pause_ms,
        json,
    })
}

fn parse_flag<T>(flag: &str, raw: &str, min: Option<T>) -> Result<T>
where
    T: std::str::FromStr + PartialOrd + std::fmt::Display,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let value = raw
        .parse::<T>()
        .with_context(|| format!("invalid {flag} value `{raw}`"))?;
    if let Some(min) = min
        && value < min
    {
        bail!("{flag} must be at least {min}");
    }
    Ok(value)
}

fn resolve_path(root: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    }
}

fn build_probe_env(sandbox: &HostSandbox) -> Result<BTreeMap<String, String>> {
    let bin_dir = sandbox.root_path().join("bin");
    std::fs::create_dir_all(&bin_dir).with_context(|| format!("creating {}", bin_dir.display()))?;
    for required in ["tmux", "git"] {
        let target = find_on_path(required)
            .with_context(|| format!("`{required}` is required on PATH for palette-latency"))?;
        symlink_tool(&target, &bin_dir.join(required))?;
    }
    for optional in ["sh", "tput"] {
        if let Some(target) = find_on_path(optional) {
            symlink_tool(&target, &bin_dir.join(optional))?;
        }
    }

    let mut env = BTreeMap::new();
    for (key, value) in sandbox.env_map() {
        env.insert((*key).to_owned(), value.to_string_lossy().into_owned());
    }
    env.insert(
        "PATH".to_owned(),
        format!("{}:/usr/bin:/bin", bin_dir.display()),
    );
    env.insert("SHELL".to_owned(), "/bin/sh".to_owned());
    env.insert("TERM".to_owned(), "xterm-256color".to_owned());
    env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
    env.insert("LANG".to_owned(), "C.UTF-8".to_owned());
    Ok(env)
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn symlink_tool(target: &Path, link: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, link)
        .with_context(|| format!("symlinking {} -> {}", link.display(), target.display()))
}

fn inspect_binary(
    path: &Path,
    idx: usize,
    total: usize,
    env: &BTreeMap<String, String>,
) -> Result<BinaryIdentity> {
    if !path.is_file() {
        bail!(
            "binary not found: {} (build with `cargo build --release -p rimz --bin rimz --locked`)",
            path.display()
        );
    }
    let size_bytes = std::fs::metadata(path)
        .with_context(|| format!("reading metadata for {}", path.display()))?
        .len();
    let output = probe_command(path, env)
        .arg("--version")
        .output()
        .with_context(|| format!("running `{} --version`", path.display()))?;
    if !output.status.success() {
        bail!(
            "`{} --version` failed ({}): {}",
            path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let label = if total == 1 {
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("rimz")
            .to_owned()
    } else {
        let tail = path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or("bin");
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("rimz");
        format!("#{}: {tail}/{name}", idx + 1)
    };
    Ok(BinaryIdentity {
        label,
        path: path.display().to_string(),
        version,
        size_bytes,
    })
}

fn seed_synthetic_home(rimz_home: &Path, profiles: usize) -> Result<()> {
    let agents_dir = rimz_home.join("agents");
    let skills_dir = rimz_home.join("skills");
    std::fs::create_dir_all(&agents_dir)
        .with_context(|| format!("creating {}", agents_dir.display()))?;
    std::fs::create_dir_all(&skills_dir)
        .with_context(|| format!("creating {}", skills_dir.display()))?;

    std::fs::write(rimz_home.join("config.toml"), "[mux]\ndefault = \"tmux\"\n")
        .context("writing synthetic config.toml")?;
    std::fs::write(
        rimz_home.join("theme.toml"),
        "[theme]\nstyle = \"modern\"\n",
    )
    .context("writing synthetic theme.toml")?;

    for skill in 1..=SYNTHETIC_SKILLS {
        let dir = skills_dir.join(format!("probe-skill-{skill:02}"));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: probe-skill-{skill:02}\ndescription: Synthetic skill {skill:02} for latency probe\n---\nFollow repo conventions.\n"
            ),
        )?;
    }

    for idx in 1..=profiles {
        let harness = if idx % 2 == 1 { "claude" } else { "codex" };
        let body = format!(
            "---\ndescription: Synthetic {harness} profile {idx:02} for palette latency probe\nharness: {harness}\ntools: []\n---\nWork cleanly on task {idx:02}.\n"
        );
        std::fs::write(agents_dir.join(format!("probe-{idx:02}.md")), body)?;
    }
    Ok(())
}

fn copy_seeded_home(source: &Path, rimz_home: &Path) -> Result<()> {
    if !source.is_dir() {
        bail!("--seed-from directory does not exist: {}", source.display());
    }
    std::fs::create_dir_all(rimz_home)?;
    for file in ["config.toml", "theme.toml"] {
        let src = source.join(file);
        if src.is_file() {
            std::fs::copy(&src, rimz_home.join(file))
                .with_context(|| format!("copying {}", src.display()))?;
        }
    }
    for dir in [
        "agents",
        "subagents",
        "teams",
        "traits",
        "packs",
        "workflows",
        "skills",
        "launch-history",
        "command-history",
    ] {
        let src = source.join(dir);
        if src.is_dir() {
            copy_dir_recursive(&src, &rimz_home.join(dir))?;
        }
    }
    // Definitions copied from `~/.rimz` may name skills under sibling `~/.agents/skills`.
    if !rimz_home.join("skills").exists()
        && let Some(parent) = source.parent()
    {
        let sibling_skills = parent.join(".agents/skills");
        if sibling_skills.is_dir() {
            copy_dir_recursive(&sibling_skills, &rimz_home.join("skills"))?;
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("creating {}", dst.display()))?;
    for entry in std::fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = std::fs::metadata(&src_path);
        match meta {
            Ok(meta) if meta.is_dir() => copy_dir_recursive(&src_path, &dst_path)?,
            Ok(meta) if meta.is_file() => {
                std::fs::copy(&src_path, &dst_path)
                    .with_context(|| format!("copying {}", src_path.display()))?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn init_fixture_repo(repo: &Path, env: &BTreeMap<String, String>) -> Result<()> {
    std::fs::create_dir_all(repo).with_context(|| format!("creating {}", repo.display()))?;
    for git_args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.email=probe@rimz.test",
            "-c",
            "user.name=RimZ Probe",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "probe init",
        ][..],
    ] {
        let output = probe_command("git", env)
            .args(git_args)
            .current_dir(repo)
            .output()
            .with_context(|| format!("running `git {git_args:?}`"))?;
        if !output.status.success() {
            bail!(
                "`git {git_args:?}` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    }
    Ok(())
}

fn start_seeded_room(
    bin: &Path,
    repo: &Path,
    cards: usize,
    sandbox: &HostSandbox,
    env: &BTreeMap<String, String>,
) -> Result<TmuxServerGuard> {
    let start = probe_command(bin, env)
        .args(["--tmux", "start", "--no-attach"])
        .current_dir(repo)
        .output()
        .with_context(|| format!("starting probe room with {}", bin.display()))?;
    if !start.status.success() {
        bail!(
            "`rimz --tmux start --no-attach` failed ({}): {}",
            start.status,
            String::from_utf8_lossy(&start.stderr).trim()
        );
    }

    let sock = sandbox.env_map()["XDG_RUNTIME_DIR"].join("rimz/tmux/server");
    let guard = TmuxServerGuard {
        sock: sock.clone(),
        env: env.clone(),
    };

    let sessions = probe_command("tmux", env)
        .arg("-S")
        .arg(&sock)
        .args(["list-sessions", "-F", "#{session_name}"])
        .output()
        .context("listing probe tmux sessions")?;
    if !sessions.status.success() {
        bail!(
            "listing probe tmux sessions failed ({}): {}",
            sessions.status,
            String::from_utf8_lossy(&sessions.stderr).trim()
        );
    }
    let session = String::from_utf8_lossy(&sessions.stdout)
        .lines()
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .context("probe tmux server started no session")?
        .to_owned();

    // Trailing colon targets the session rather than window 0 (see docs/contributing/probes.md).
    let target = format!("{session}:");
    for _ in 1..cards {
        let status = probe_command("tmux", env)
            .arg("-S")
            .arg(&sock)
            .args(["new-window", "-d", "-t", &target, "-c"])
            .arg(repo)
            .arg("/bin/sh")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("creating probe card window")?;
        if !status.success() {
            bail!("`tmux new-window` failed with {status}");
        }
    }

    wait_for_published_cards(bin, repo, cards, sandbox, env)?;
    Ok(guard)
}

fn wait_for_published_cards(
    bin: &Path,
    repo: &Path,
    expected_cards: usize,
    sandbox: &HostSandbox,
    env: &BTreeMap<String, String>,
) -> Result<()> {
    let ws_root = sandbox.env_map()["XDG_RUNTIME_DIR"].join("rimz/ws");
    let started = Instant::now();
    let deadline = started + PUBLISH_TIMEOUT;
    let mut nudged = false;
    let mut last_count = 0usize;
    while Instant::now() < deadline {
        if let Some(count) = published_pane_count(&ws_root) {
            last_count = count;
            if count >= expected_cards {
                return Ok(());
            }
        }
        if !nudged && started.elapsed() >= PUBLISH_NUDGE_AFTER {
            nudged = true;
            let _ = probe_command(bin, env)
                .args(["--mux", "tmux", "sidebar", "snapshot", "--json"])
                .current_dir(repo)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        thread::sleep(Duration::from_millis(50));
    }
    bail!(
        "probe room published {last_count} work panes after {}s (expected at least {expected_cards})",
        PUBLISH_TIMEOUT.as_secs()
    );
}

fn published_pane_count(ws_root: &Path) -> Option<usize> {
    let entries = std::fs::read_dir(ws_root).ok()?;
    for entry in entries.flatten() {
        let snapshot_path = entry.path().join("lanes/snapshot.json");
        let Ok(bytes) = std::fs::read(&snapshot_path) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        if let Some(tabs) = value.get("tabs").and_then(serde_json::Value::as_array) {
            let panes: usize = tabs
                .iter()
                .filter_map(|tab| tab.get("panes")?.as_array())
                .map(|panes| panes.iter().filter(|pane| !is_sidebar_pane(pane)).count())
                .sum();
            return Some(panes);
        }
    }
    None
}

fn is_sidebar_pane(pane: &serde_json::Value) -> bool {
    if pane
        .get("title")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|title| title.trim() == SIDEBAR_CHROME_TITLE)
    {
        return true;
    }
    let Some(current) = pane.get("current") else {
        return false;
    };
    if current
        .get("command")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|cmd| {
            let first = cmd.split_whitespace().next().unwrap_or_default();
            let base = Path::new(first)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(first);
            base == SIDEBAR_CHROME_TITLE
        })
    {
        return true;
    }
    current
        .get("spawn_command")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|spawn| {
            spawn.contains(SIDEBAR_CHROME_TITLE)
                || (spawn.contains("sidebar") && spawn.contains("serve"))
        })
}

fn count_loaded_profiles(bin: &Path, repo: &Path, env: &BTreeMap<String, String>) -> Option<usize> {
    let output = probe_command(bin, env)
        .args(["agents", "profiles", "--json"])
        .current_dir(repo)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout)
        .ok()
        .map(|profiles| profiles.len())
}

fn time_one_run(
    bin: &Path,
    mode: ProbeMode,
    repo: &Path,
    sandbox_root: &Path,
    env: &BTreeMap<String, String>,
    config: &ProbeConfig,
    run_number: usize,
) -> Result<RunSample> {
    let rows = NonZeroU16::new(config.rows).context("--rows must be non-zero")?;
    let cols = NonZeroU16::new(config.cols).context("--cols must be non-zero")?;
    let winsize = Winsize {
        ws_row: config.rows,
        ws_col: config.cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = openpty(Some(&winsize), None).context("opening PTY for palette-latency")?;
    let master_read_fd = pty.master.try_clone().context("cloning PTY master fd")?;
    let mut reader = File::from(master_read_fd);
    let mut writer = File::from(pty.master);

    let slave_stdout = pty.slave.try_clone().context("cloning PTY slave stdout")?;
    let slave_stderr = pty.slave.try_clone().context("cloning PTY slave stderr")?;

    let ready_sock_path = sandbox_root.join("pty-ready.sock");
    let _ = std::fs::remove_file(&ready_sock_path);
    let ready_listener = UnixListener::bind(&ready_sock_path)
        .with_context(|| format!("binding {}", ready_sock_path.display()))?;

    let (tx, rx) = mpsc::channel::<(Instant, Vec<u8>)>();
    let reader_thread = thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(count) = reader.read(&mut chunk) {
            if count == 0 {
                break;
            }
            let now = Instant::now();
            if tx.send((now, chunk[..count].to_vec())).is_err() {
                break;
            }
        }
    });

    let mut command = Command::new(sandbox::self_executable()?);
    command.env_clear();
    command.envs(env);
    command.current_dir(repo);
    command
        .arg(PTY_EXEC_ARG)
        .arg(&ready_sock_path)
        .arg(bin)
        .args(["palette", "--mode", mode.as_str()])
        .stdin(Stdio::from(pty.slave))
        .stdout(Stdio::from(slave_stdout))
        .stderr(Stdio::from(slave_stderr));

    let mut child = command.spawn().with_context(|| {
        format!(
            "spawning {} palette --mode {}",
            bin.display(),
            mode.as_str()
        )
    })?;
    // Close the parent's copies of the PTY slave fds immediately so master reads hit EOF/EIO as
    // soon as the child exits instead of hanging `reader_thread.join()`.
    drop(command);
    // Accept the helper's ready connection, stamp t0, then release it to call execve() so a
    // late-scheduled parent cannot shorten the measurement by stamping after exec begins.
    let ready_result = release_ready_child(&ready_listener, || Ok(child.try_wait()?), EXIT_TIMEOUT);
    drop(ready_listener);
    let _ = std::fs::remove_file(&ready_sock_path);
    let t0 = match ready_result {
        Ok(t0) => t0,
        Err(error) => {
            let _ = child.kill();
            let _ = wait_child_bounded(&mut child);
            drop(writer);
            let _ = reader_thread.join();
            return Err(error).with_context(|| {
                format!(
                    "{} mode={} run {run_number} failed ready handshake",
                    bin.display(),
                    mode.as_str()
                )
            });
        }
    };

    let mut parser = vt100::Parser::new(rows, cols, 0);
    let mut cpr_tail = Vec::new();
    let mut alt_tail = Vec::new();
    let mut first_byte_ms = None;
    let mut alt_screen_ms = None;
    let mut cpr_ms = None;
    let mut cpr_count = 0usize;
    let mut frame_ms = None;
    let mut ready_ms = None;
    let deadline = t0 + FRAME_TIMEOUT;

    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Ok((now, chunk)) => {
                let elapsed = ms_since(t0, now);
                if first_byte_ms.is_none() {
                    first_byte_ms = Some(elapsed);
                }
                if alt_screen_ms.is_none()
                    && scan_sequence(&mut alt_tail, &chunk, ALT_SCREEN_SEQ) > 0
                {
                    alt_screen_ms = Some(elapsed);
                }
                let queries = scan_sequence(&mut cpr_tail, &chunk, CPR_QUERY);
                if queries > 0 {
                    if cpr_ms.is_none() {
                        cpr_ms = Some(elapsed);
                    }
                    cpr_count += queries;
                    for _ in 0..queries {
                        writer.write_all(CPR_REPLY)?;
                    }
                    writer.flush()?;
                }
                parser.process(&chunk);
                let footer = bottom_row(&parser, config.rows, config.cols);
                let screen = parser.screen().contents();
                match classify_frame(&screen, &footer, mode, config.cards) {
                    FrameCheck::Error(error) => {
                        let _ = writer.write_all(b"\x03");
                        let _ = writer.flush();
                        let _ = wait_child_bounded(&mut child);
                        drop(writer);
                        let _ = reader_thread.join();
                        bail!(
                            "{} mode={} run {run_number} rendered an error frame ({error}):\n{screen}",
                            bin.display(),
                            mode.as_str()
                        );
                    }
                    FrameCheck::Ready { loader_ready } => {
                        if frame_ms.is_none() {
                            frame_ms = Some(elapsed);
                        }
                        if mode == ProbeMode::New && loader_ready && ready_ms.is_none() {
                            ready_ms = Some(elapsed);
                        }
                        if frame_ms.is_some() && (mode != ProbeMode::New || ready_ms.is_some()) {
                            break;
                        }
                    }
                    FrameCheck::Pending => {}
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(status) = child.try_wait()? {
                    let screen = parser.screen().contents();
                    drop(writer);
                    let _ = reader_thread.join();
                    bail!(
                        "{} mode={} run {run_number} exited ({status:?}) before first frame:\n{screen}",
                        bin.display(),
                        mode.as_str()
                    );
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let Some(frame_ms) = frame_ms else {
        let screen = parser.screen().contents();
        let _ = writer.write_all(b"\x03");
        let _ = writer.flush();
        let _ = wait_child_bounded(&mut child);
        drop(writer);
        let _ = reader_thread.join();
        bail!(
            "{} mode={} run {run_number} did not draw expected first frame within {}s:\n{screen}",
            bin.display(),
            mode.as_str(),
            FRAME_TIMEOUT.as_secs()
        );
    };
    if mode == ProbeMode::New && ready_ms.is_none() {
        let screen = parser.screen().contents();
        let _ = writer.write_all(b"\x03");
        let _ = writer.flush();
        let _ = wait_child_bounded(&mut child);
        drop(writer);
        let _ = reader_thread.join();
        bail!(
            "{} mode={} run {run_number} did not reach loader-ready frame within {}s:\n{screen}",
            bin.display(),
            mode.as_str(),
            FRAME_TIMEOUT.as_secs()
        );
    }

    writer.write_all(b"\x03")?;
    writer.flush()?;
    let exit_status = wait_child_bounded(&mut child)?;
    let exit_ms = ms_since(t0, Instant::now());
    drop(writer);
    let _ = reader_thread.join();

    if !exit_status.success() {
        bail!(
            "{} mode={} run {run_number} exited non-zero after Ctrl-c: {exit_status:?}",
            bin.display(),
            mode.as_str()
        );
    }

    Ok(RunSample {
        run: run_number,
        first_byte_ms,
        alt_screen_ms,
        cpr_ms,
        frame_ms,
        ready_ms,
        exit_ms,
        cpr_count,
    })
}

fn wait_child_bounded(child: &mut Child) -> Result<ExitStatus> {
    let deadline = Instant::now() + EXIT_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Ok(child.wait()?);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn bottom_row(parser: &vt100::Parser, rows: u16, cols: u16) -> String {
    parser
        .screen()
        .rows(0, cols)
        .nth(usize::from(rows.saturating_sub(1)))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn ms_since(start: Instant, end: Instant) -> f64 {
    end.saturating_duration_since(start).as_secs_f64() * 1000.0
}

fn scan_sequence(tail: &mut Vec<u8>, chunk: &[u8], needle: &[u8]) -> usize {
    let mut combined = Vec::with_capacity(tail.len() + chunk.len());
    combined.extend_from_slice(tail);
    combined.extend_from_slice(chunk);

    let mut count = 0usize;
    let mut pos = 0usize;
    while pos + needle.len() <= combined.len() {
        if &combined[pos..pos + needle.len()] == needle {
            count += 1;
            pos += needle.len();
        } else {
            pos += 1;
        }
    }

    let keep = needle.len().saturating_sub(1);
    let tail_start = combined.len().saturating_sub(keep);
    tail.clear();
    tail.extend_from_slice(&combined[tail_start..]);
    count
}

#[derive(Debug, PartialEq, Eq)]
enum FrameCheck {
    Pending,
    Ready { loader_ready: bool },
    Error(String),
}

fn classify_frame(screen: &str, footer: &str, mode: ProbeMode, cards: usize) -> FrameCheck {
    if let Some(error) = screen_error_message(screen, footer, mode, cards) {
        return FrameCheck::Error(error);
    }
    if !frame_matches_mode(screen, footer, mode, cards) {
        return FrameCheck::Pending;
    }
    let loader_ready = mode != ProbeMode::New || new_loader_ready(screen, footer);
    FrameCheck::Ready { loader_ready }
}

fn frame_matches_mode(screen: &str, footer: &str, mode: ProbeMode, cards: usize) -> bool {
    match mode {
        ProbeMode::Cards if cards > 0 => footer.contains("$ rimz pane focus"),
        ProbeMode::Cards => footer.contains("esc close") || footer.contains("nothing to run"),
        ProbeMode::Commands => {
            footer.contains("$ rimz agents list")
                || footer.contains("$ rimz config set theme.scheme")
                || (screen.contains("[> Commands]") && footer.contains("$ rimz "))
        }
        ProbeMode::New => {
            screen.contains("[+ New]")
                || footer.contains("esc close")
                || footer.contains("$ rimz agents launch")
                || footer.contains("$ rimz teams launch")
        }
        ProbeMode::Keys => {
            screen.contains("[? Keys]")
                && (footer.contains("esc for j/k") || footer.contains("esc close"))
        }
    }
}

fn new_loader_ready(screen: &str, footer: &str) -> bool {
    (screen.contains('▶') && (footer.contains("$ rimz agents") || footer.contains("$ rimz teams")))
        || screen.contains("no matching profile")
}

fn screen_error_message(
    screen: &str,
    footer: &str,
    mode: ProbeMode,
    cards: usize,
) -> Option<String> {
    for needle in [
        "no sidebar has published",
        "reading the room:",
        "loading machine config:",
        "no live RimZ room",
        "palette needs 32x8",
        "cursor position could not be read",
    ] {
        if screen.contains(needle) {
            return Some(needle.to_owned());
        }
    }
    if mode != ProbeMode::New
        && !(mode == ProbeMode::Cards && cards == 0)
        && footer.starts_with("nothing to run")
    {
        return Some("footer rendered `nothing to run`".to_owned());
    }
    None
}

fn summarize_ms(samples: &[f64]) -> Result<Stats> {
    if samples.is_empty() {
        bail!("cannot summarize empty latency sample slice");
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    Ok(Stats {
        median_ms: nearest_rank(&sorted, 50),
        p90_ms: nearest_rank(&sorted, 90),
        min_ms: sorted[0],
        max_ms: sorted[sorted.len() - 1],
    })
}

/// Nearest-rank percentile matching `crates/rimz/benches/hotpath.rs`.
fn nearest_rank(sorted: &[f64], percentile: usize) -> f64 {
    let idx = (sorted.len() * percentile).div_ceil(100).saturating_sub(1);
    sorted[idx.min(sorted.len() - 1)]
}

fn read_loadavg() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|text| {
            text.split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "n/a".to_owned())
}

#[expect(
    clippy::print_stdout,
    reason = "palette-latency report is the command's stdout contract"
)]
fn print_report(report: &ProbeReport, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    println!(
        "Host load average: before {} | after {}",
        report.load_before, report.load_after
    );
    let loaded = report
        .fixture
        .profiles_loaded
        .map_or_else(|| "n/a".to_owned(), |count| count.to_string());
    println!(
        "Fixture: {}, profiles loaded: {}, cards: {}, pty: {}x{}, N={}, pause={}ms",
        report.fixture.seed,
        loaded,
        report.fixture.cards,
        report.fixture.cols,
        report.fixture.rows,
        report.fixture.runs,
        report.fixture.pause_ms,
    );
    println!();
    println!("| Binary | Path | Version | Size (MiB) |");
    println!("| --- | --- | --- | ---: |");
    for bin in &report.binaries {
        println!(
            "| {} | `{}` | `{}` | {:.1} |",
            bin.label,
            bin.path,
            bin.version,
            bin.size_bytes as f64 / (1024.0 * 1024.0)
        );
    }
    println!();
    println!(
        "| Binary | Mode | N | Alt-screen med (ms) | Frame med (ms) | Frame p90 (ms) | Ready med (ms) | Min / Max (ms) | ESC[6n |"
    );
    println!("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
    for row in &report.results {
        let alt = row.alt_screen.map_or_else(
            || "n/a".to_owned(),
            |stats| format!("{:.1}", stats.median_ms),
        );
        let ready = row.ready.map_or_else(
            || "n/a".to_owned(),
            |stats| format!("{:.1}", stats.median_ms),
        );
        println!(
            "| {} | {} | {} | {} | {:.1} | {:.1} | {} | {:.1} / {:.1} | {} |",
            row.binary,
            row.mode.as_str(),
            row.runs,
            alt,
            row.frame.median_ms,
            row.frame.p90_ms,
            ready,
            row.frame.min_ms,
            row.frame.max_ms,
            row.cpr_total
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn parse_config_defaults_and_flags() {
        let root = Path::new("/repo");
        let defaults = parse_config(root, &[]).unwrap();
        assert_eq!(defaults.bins, vec![root.join("target/release/rimz")]);
        assert_eq!(defaults.runs, 10);
        assert_eq!(
            defaults.modes,
            vec![ProbeMode::Cards, ProbeMode::Commands, ProbeMode::New]
        );
        assert_eq!(defaults.profiles, 40);
        assert_eq!(defaults.cards, 31);
        assert_eq!(defaults.seed_from, None);
        assert_eq!(defaults.cols, 100);
        assert_eq!(defaults.rows, 30);
        assert_eq!(defaults.pause_ms, 200);
        assert!(!defaults.json);

        let custom = parse_config(
            root,
            &strings(&[
                "--bin",
                "/usr/local/bin/rimz",
                "--bin",
                "target/release/rimz",
                "-n",
                "5",
                "--modes",
                "cards,new",
                "--profiles",
                "20",
                "--cards",
                "12",
                "--seed-from",
                "/tmp/seed",
                "--cols",
                "80",
                "--rows",
                "24",
                "--pause-ms",
                "50",
                "--json",
            ]),
        )
        .unwrap();
        assert_eq!(
            custom.bins,
            vec![
                PathBuf::from("/usr/local/bin/rimz"),
                root.join("target/release/rimz"),
            ]
        );
        assert_eq!(custom.runs, 5);
        assert_eq!(custom.modes, vec![ProbeMode::Cards, ProbeMode::New]);
        assert_eq!(custom.profiles, 20);
        assert_eq!(custom.cards, 12);
        assert_eq!(custom.seed_from, Some(PathBuf::from("/tmp/seed")));
        assert_eq!(custom.cols, 80);
        assert_eq!(custom.rows, 24);
        assert_eq!(custom.pause_ms, 50);
        assert!(custom.json);

        let keys_only = parse_config(root, &strings(&["--mode", "keys"])).unwrap();
        assert_eq!(keys_only.modes, vec![ProbeMode::Keys]);
    }

    #[test]
    fn parse_config_rejects_invalid_arguments() {
        let root = Path::new("/repo");
        for (bad, expected) in [
            (vec!["--unknown"], "unknown palette-latency argument"),
            (vec!["--runs", "0"], "must be at least 1"),
            (vec!["--mode", "bogus"], "unknown palette mode"),
            (vec!["--cols", "31"], "must be at least 32"),
            (vec!["--rows", "7"], "must be at least 8"),
            (vec!["--bin"], "--bin requires a value"),
            (vec!["--cards", "0"], "--cards must be at least 1"),
        ] {
            let err = parse_config(root, &strings(&bad)).unwrap_err().to_string();
            assert!(
                err.contains(expected),
                "args {bad:?}: expected `{expected}` in `{err}`"
            );
        }
    }

    #[test]
    fn summarize_ms_uses_nearest_rank_percentiles() {
        assert!(summarize_ms(&[]).is_err());

        let one = summarize_ms(&[12.5]).unwrap();
        assert_eq!(one.median_ms, 12.5);
        assert_eq!(one.p90_ms, 12.5);
        assert_eq!(one.min_ms, 12.5);
        assert_eq!(one.max_ms, 12.5);

        // Unsorted 10 samples 1..=10: nearest-rank p50 = ceil(5.0) -> index 4 -> 5.0,
        // p90 = ceil(9.0) -> index 8 -> 9.0.
        let ten = summarize_ms(&[10.0, 3.0, 7.0, 1.0, 9.0, 5.0, 2.0, 8.0, 4.0, 6.0]).unwrap();
        assert_eq!(ten.median_ms, 5.0);
        assert_eq!(ten.p90_ms, 9.0);
        assert_eq!(ten.min_ms, 1.0);
        assert_eq!(ten.max_ms, 10.0);
    }

    #[test]
    fn scan_cpr_queries_detects_split_and_multiple_queries() {
        let mut tail = Vec::new();
        assert_eq!(scan_sequence(&mut tail, b"\x1b[?1049h\x1b[", CPR_QUERY), 0);
        assert_eq!(scan_sequence(&mut tail, b"6nhello\x1b[6n", CPR_QUERY), 2);
        assert_eq!(scan_sequence(&mut tail, b"done", CPR_QUERY), 0);
    }

    #[test]
    fn footer_and_error_screen_classification_match_baseline_and_branch() {
        assert_eq!(
            classify_frame(
                "[Agents] + New > Commands\n$ rimz pane focus %0",
                "$ rimz pane focus %0          ⏎ go to pane  esc for j/k",
                ProbeMode::Cards,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "Agents + New [> Commands]\n$ rimz agents list",
                "$ rimz agents list                     ⏎ run  esc for j/k",
                ProbeMode::Commands,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "Agents + New [> Commands] ? Keys\n$ rimz config set theme.scheme ‹scheme›",
                "$ rimz config set theme.scheme ‹scheme›  ⏎ choose  esc for j/k",
                ProbeMode::Commands,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "Agents + New [> Commands] ? Keys\n$ rimz doctor",
                "$ rimz doctor                           ⏎ run  esc for j/k",
                ProbeMode::Commands,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "Agents + New > Commands [? Keys]\n$ rimz sidebar focus --toggle",
                "$ rimz sidebar focus --toggle           ⏎ run  esc for j/k",
                ProbeMode::Keys,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "Agents + New > Commands [? Keys]\nopens the Agents tab",
                "opens the Agents tab                    ⏎ open  esc for j/k",
                ProbeMode::Keys,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "  Agents  [+ New]  > Commands\n+\nnothing to run    esc close",
                "nothing to run                                     esc close",
                ProbeMode::New,
                31
            ),
            FrameCheck::Ready {
                loader_ready: false
            }
        );
        assert_eq!(
            classify_frame(
                "  Agents  [+ New]  > Commands\n▶ brainstormer\n$ rimz agents launch brainstormer",
                "$ rimz agents launch brainstormer                   ⏎ launch",
                ProbeMode::New,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "  Agents  [+ New]  > Commands\n▶ peer\n$ rimz teams launch peer",
                "$ rimz teams launch peer                            ⏎ launch",
                ProbeMode::New,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "  Agents  [+ New]  > Commands\n  no matching profile",
                "nothing to run                             ⌫ erase  esc for j/k",
                ProbeMode::New,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert!(matches!(
            classify_frame(
                "  Agents  [+ New]  > Commands\nno live RimZ room `foo`; run `rimz start` first",
                "nothing to run                                     esc close",
                ProbeMode::New,
                31
            ),
            FrameCheck::Error(_)
        ));
        assert!(matches!(
            classify_frame(
                "[Agents] + New > Commands\nreading the room: boom",
                "nothing to run",
                ProbeMode::Cards,
                31
            ),
            FrameCheck::Error(_)
        ));
        assert!(matches!(
            classify_frame(
                "[Agents] + New > Commands",
                "nothing to run",
                ProbeMode::Cards,
                31
            ),
            FrameCheck::Error(_)
        ));
    }

    #[test]
    fn classify_frame_accepts_keys_for_non_rimz_keymaps() {
        assert_eq!(
            classify_frame(
                "Agents + New > Commands [? Keys]\nNORMAL",
                "press Ctrl+b in your pane                          esc for j/k",
                ProbeMode::Keys,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "Agents + New > Commands [? Keys]\nNORMAL",
                "press Ctrl+g in your pane                          esc for j/k",
                ProbeMode::Keys,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame(
                "Agents + New > Commands [? Keys]\nNORMAL",
                "press Ctrl+b in your pane                            esc close",
                ProbeMode::Keys,
                31
            ),
            FrameCheck::Ready { loader_ready: true }
        );
        assert_eq!(
            classify_frame("Agents + New > Commands [? Keys]", "", ProbeMode::Keys, 31),
            FrameCheck::Pending
        );
    }

    #[test]
    fn copy_seeded_home_copies_launch_history() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let hist = src.path().join("launch-history");
        std::fs::create_dir_all(&hist).unwrap();
        std::fs::write(hist.join("combinations.json"), "{}").unwrap();
        copy_seeded_home(src.path(), dst.path()).unwrap();
        assert!(
            dst.path()
                .join("launch-history/combinations.json")
                .is_file()
        );
    }

    #[test]
    fn copy_seeded_home_copies_command_history() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let hist = src.path().join("command-history");
        std::fs::create_dir_all(&hist).unwrap();
        std::fs::write(hist.join("commands.json"), "{}").unwrap();
        copy_seeded_home(src.path(), dst.path()).unwrap();
        assert!(dst.path().join("command-history/commands.json").is_file());
    }

    #[test]
    fn seed_synthetic_home_writes_profiles_skills_and_configs() {
        let dir = tempfile::tempdir().unwrap();
        seed_synthetic_home(dir.path(), 40).unwrap();
        assert!(dir.path().join("config.toml").is_file());
        assert!(dir.path().join("theme.toml").is_file());
        let agents: Vec<_> = std::fs::read_dir(dir.path().join("agents"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(agents.len(), 40);
        let first = std::fs::read_to_string(dir.path().join("agents/probe-01.md")).unwrap();
        assert!(first.contains("description:"));
        assert!(first.contains("tools: []"));
        assert!(dir.path().join("skills/probe-skill-01/SKILL.md").is_file());
    }

    #[test]
    fn ready_handshake_holds_child_until_after_parent_stamps_t0() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join("ready.sock");
        let listener = UnixListener::bind(&sock_path).unwrap();

        let child_sock = sock_path.clone();
        let child = thread::spawn(move || {
            wait_for_parent_release(&child_sock).unwrap();
            Instant::now()
        });

        // Simulate a late-scheduled parent: child connects while parent is delayed, and must stay
        // blocked until the parent stamps t0 and sends the release byte.
        thread::sleep(Duration::from_millis(30));
        let t0 = release_ready_child(&listener, || Ok(None), Duration::from_secs(2)).unwrap();
        let released_at = child.join().unwrap();
        assert!(
            released_at >= t0,
            "child proceeded {:?} before parent stamped t0",
            t0.saturating_duration_since(released_at)
        );
    }

    #[test]
    fn published_pane_count_skips_sidebar_panes() {
        let dir = tempfile::tempdir().unwrap();
        let lanes = dir.path().join("ws-1/lanes");
        std::fs::create_dir_all(&lanes).unwrap();
        let snapshot = serde_json::json!({
            "tabs": [
                {
                    "panes": [
                        {
                            "pane_id": "%0",
                            "title": "rimz-sidebar",
                            "current": { "command": "rimz-sidebar" }
                        },
                        {
                            "pane_id": "%1",
                            "title": "work-1",
                            "current": { "command": "sh" }
                        }
                    ]
                },
                {
                    "panes": [
                        {
                            "pane_id": "%2",
                            "title": "rimz",
                            "current": {
                                "command": "rimz",
                                "spawn_command": "/usr/local/bin/rimz sidebar serve --session s"
                            }
                        },
                        {
                            "pane_id": "%3",
                            "title": "rimz-sidebar",
                            "current": { "command": "/usr/local/bin/rimz" }
                        },
                        {
                            "pane_id": "%4",
                            "title": "work-2",
                            "current": { "command": "/bin/sh" }
                        }
                    ]
                }
            ]
        });
        std::fs::write(
            lanes.join("snapshot.json"),
            serde_json::to_vec(&snapshot).unwrap(),
        )
        .unwrap();

        assert_eq!(published_pane_count(dir.path()), Some(2));
    }
}
