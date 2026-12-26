pub mod aliases;
pub mod browser;
pub mod forward;
pub mod link;
pub mod paste;
pub mod reachability;
pub mod recovery;
pub mod setup;
pub mod tty;
pub mod upload;
pub mod version;
pub mod web;

use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::ids::MuxName;
use crate::mux::{CLIENT_SIZE_ENV, CommandSpec};
use crate::proc::REMOTE_LINEAGE_ENV;

pub use crate::mux::{
    OUTER_SCROLL_BRACKET_ENV, REMOTE_CLIENT_VERSION_ENV, REMOTE_FORCE_VERSION_ENV,
    REMOTE_RECONNECT_ENV, REMOTE_SUPERVISED_ENV,
};

const SSH_KEEPALIVE_ARGS: [&str; 4] =
    ["-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"];

const SSH_BIN_ENV: &str = "RIMZ_SSH_BIN";

const INFOCMP_BIN_ENV: &str = "RIMZ_INFOCMP_BIN";

pub const SSH_TRANSPORT_EXIT: i32 = 255;

pub const REMOTE_RIMZ_MISSING_EXIT: i32 = 127;

pub const REMOTE_VERSION_SKEW_EXIT: i32 = 65;

pub const REMOTE_VERSION_INCOMPATIBLE_EXIT: i32 = 66;

pub const REMOTE_PATH_MISSING_EXIT: i32 = 67;

pub const REMOTE_SESSION_LOST_EXIT: i32 = 68;

#[derive(Clone, Debug, PartialEq, Eq)]
enum RemoteSpec {
    Path(String),
    Session(String),
    Auto(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteTarget {
    destination: SshDestination,
    spec: RemoteSpec,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshDestination {
    destination: String,
    host: String,
}

#[derive(Clone, Copy)]
enum DestinationSuffix {
    Forbidden,
    Required,
}

struct ParsedDestination<'a> {
    destination: SshDestination,
    suffix: Option<&'a str>,
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteTargetError {
    #[error("remote target is empty; expected `[user@]host:<session-or-path>`")]
    Empty,
    #[error(
        "remote target `{0}` is missing the `:<session-or-path>` part; \
         expected `[user@]host:<session-or-path>` — e.g. `dev-box:query-engine` \
         or `dev-box:~/code/query-engine`"
    )]
    MissingColon(String),
    #[error(
        "remote target `{0}` has an empty host; expected `[user@]host:<session-or-path>` \
         — bracket IPv6 hosts: `[::1]:query-engine`"
    )]
    EmptyHost(String),
    #[error(
        "remote target `{0}` has nothing after the `:`; give a session name \
         (`dev-box:session:query-engine`) or a path (`dev-box:~/code/query-engine`)"
    )]
    EmptyTarget(String),
    #[error("remote target `{0}` has an empty session name; use `host:session:<name>`")]
    EmptySession(String),
    #[error(
        "remote target `{0}` has an unclosed `[` for an IPv6 host; \
         write it as `user@[::1]:<session-or-path>`"
    )]
    UnclosedBracket(String),
    #[error(
        "remote target `{0}` points at another user's home (`~user`), which the \
         quoted remote command cannot expand; spell out the absolute path — \
         e.g. `dev-box:/home/alice/code`"
    )]
    TildeUser(String),
}

impl RemoteTarget {
    pub fn parse(input: &str) -> Result<Self, RemoteTargetError> {
        let parsed = parse_destination(input, DestinationSuffix::Required)?;
        let target = parsed
            .suffix
            .ok_or_else(|| RemoteTargetError::MissingColon(input.to_owned()))?;
        if target.is_empty() {
            return Err(RemoteTargetError::EmptyTarget(input.to_owned()));
        }
        if target.starts_with('~') && target != "~" && !target.starts_with("~/") {
            return Err(RemoteTargetError::TildeUser(input.to_owned()));
        }
        let spec = if let Some(name) = target.strip_prefix("session:") {
            if name.is_empty() {
                return Err(RemoteTargetError::EmptySession(input.to_owned()));
            }
            RemoteSpec::Session(name.to_owned())
        } else if target.contains('/') || target.starts_with('~') {
            RemoteSpec::Path(normalize_tilde(target))
        } else {
            RemoteSpec::Auto(target.to_owned())
        };
        Ok(Self {
            destination: parsed.destination,
            spec,
        })
    }

    pub fn host_display(&self) -> &str {
        &self.destination.host
    }

    pub fn ssh_destination(&self) -> &SshDestination {
        &self.destination
    }

    pub fn remote_path(&self) -> Option<&str> {
        match &self.spec {
            RemoteSpec::Path(path) => Some(path),
            RemoteSpec::Session(_) | RemoteSpec::Auto(_) => None,
        }
    }

    fn exec_snippet(&self, path_command: &str, session_command: &str) -> String {
        self.exec_snippet_joined(path_command, session_command, ' ')
    }

    fn exec_snippet_joined(&self, path_command: &str, session_command: &str, sep: char) -> String {
        match &self.spec {
            RemoteSpec::Path(path) => {
                format!("exec {path_command}{sep}{}", quote_remote_path(path))
            }
            RemoteSpec::Session(name) => format!("exec {session_command}{sep}{}", sh_quote(name)),
            RemoteSpec::Auto(name) => {
                let path = format!("\"$HOME\"/{}", sh_quote(name));
                format!(
                    "if test -d {path}; then exec {path_command}{sep}{path}; \
                     else exec {session_command}{sep}{}; fi",
                    sh_quote(name),
                )
            }
        }
    }
}

impl SshDestination {
    pub fn parse(input: &str) -> Result<Self, RemoteTargetError> {
        Ok(parse_destination(input, DestinationSuffix::Forbidden)?.destination)
    }

    pub fn as_str(&self) -> &str {
        &self.destination
    }

    pub fn host_display(&self) -> &str {
        &self.host
    }
}

fn parse_destination(
    input: &str,
    suffix: DestinationSuffix,
) -> Result<ParsedDestination<'_>, RemoteTargetError> {
    if input.is_empty() {
        return Err(RemoteTargetError::Empty);
    }
    let bracket = if input.starts_with('[') {
        Some(0)
    } else {
        let candidate = match suffix {
            DestinationSuffix::Required => input.find("@["),
            DestinationSuffix::Forbidden => input.rfind("@["),
        }
        .map(|at| at + 1);
        match (candidate, suffix, input.find(':')) {
            (Some(open), DestinationSuffix::Required, Some(colon)) if open > colon => None,
            (candidate, _, _) => candidate,
        }
    };
    if let Some(open) = bracket {
        let rest = &input[open + 1..];
        let close = rest
            .find(']')
            .ok_or_else(|| RemoteTargetError::UnclosedBracket(input.to_owned()))?;
        let tail = &rest[close + 1..];
        let parsed_suffix = match suffix {
            DestinationSuffix::Required => Some(
                tail.strip_prefix(':')
                    .ok_or_else(|| RemoteTargetError::MissingColon(input.to_owned()))?,
            ),
            DestinationSuffix::Forbidden if tail.is_empty() => None,
            DestinationSuffix::Forbidden => {
                return Err(RemoteTargetError::MissingColon(input.to_owned()));
            }
        };
        let host = &rest[..close];
        if host.is_empty() {
            return Err(RemoteTargetError::EmptyHost(input.to_owned()));
        }
        return Ok(ParsedDestination {
            destination: SshDestination {
                destination: format!("{}[{host}]", &input[..open]),
                host: host.to_owned(),
            },
            suffix: parsed_suffix,
        });
    }
    let (destination, parsed_suffix) = match suffix {
        DestinationSuffix::Required => {
            let colon = input
                .find(':')
                .ok_or_else(|| RemoteTargetError::MissingColon(input.to_owned()))?;
            (&input[..colon], Some(&input[colon + 1..]))
        }
        DestinationSuffix::Forbidden if input.contains(':') => {
            return Err(RemoteTargetError::MissingColon(input.to_owned()));
        }
        DestinationSuffix::Forbidden => (input, None),
    };
    let host = match destination.rfind('@') {
        Some(at) => &destination[at + 1..],
        None => destination,
    };
    if host.is_empty() {
        return Err(RemoteTargetError::EmptyHost(input.to_owned()));
    }
    Ok(ParsedDestination {
        destination: SshDestination {
            destination: destination.to_owned(),
            host: host.to_owned(),
        },
        suffix: parsed_suffix,
    })
}

pub fn ssh_program() -> String {
    crate::utils::env::var(SSH_BIN_ENV).unwrap_or_else(|_| "ssh".to_owned())
}

pub fn infocmp_program() -> String {
    crate::utils::env::var(INFOCMP_BIN_ENV).unwrap_or_else(|_| "infocmp".to_owned())
}

pub fn remote_lineage(target: &RemoteTarget, local_hostname: &str, local_user: &str) -> String {
    let (spec_kind, spec) = match &target.spec {
        RemoteSpec::Path(path) => ("path", path.as_str()),
        RemoteSpec::Session(session) => ("session", session.as_str()),
        RemoteSpec::Auto(name) => ("auto", name.as_str()),
    };
    let mut hasher = Sha256::new();
    hasher.update(b"rimz.remote-lineage.v1");
    for field in [
        local_hostname,
        local_user,
        target.host_display(),
        spec_kind,
        spec,
    ] {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field.as_bytes());
    }
    hex::encode(&hasher.finalize()[..8])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshAttachPlan {
    pub target: RemoteTarget,
    pub lineage: String,
    pub supervised: bool,
    pub force_version: bool,
    pub resume: bool,
    pub mux: Option<MuxName>,
    pub term: TermPlan,
    pub truecolor: bool,
    pub client_size: Option<(u16, u16)>,
}

#[derive(Clone, Copy, Default)]
pub struct SshAttempt<'a> {
    pub reconnect: bool,
    pub outer_scroll_bracket: bool,
    pub control: Option<&'a Path>,
}

impl SshAttachPlan {
    pub fn attach(&self, attempt: SshAttempt<'_>) -> CommandSpec {
        CommandSpec::new(ssh_program())
            .args(SSH_KEEPALIVE_ARGS)
            .args(["-o", "ConnectTimeout=10", "-o", "Compression=yes"])
            .args(attempt.control.into_iter().flat_map(control_options))
            .args(["-t", "--"])
            .arg(self.target.ssh_destination().as_str())
            .arg(guarded_snippet(self, attempt))
    }

    pub fn master(&self, control_path: &Path, connect_timeout: Duration) -> CommandSpec {
        let connect_timeout_secs = connect_timeout.as_millis().div_ceil(1000).max(1);
        CommandSpec::new(ssh_program())
            .args(SSH_KEEPALIVE_ARGS)
            .arg("-o")
            .arg(format!("ConnectTimeout={connect_timeout_secs}"))
            .args([
                "-o",
                "Compression=yes",
                "-M",
                "-N",
                "-o",
                "BatchMode=yes",
                "-o",
                "ControlPersist=no",
                "-o",
                "ConnectionAttempts=1",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
            ])
            .arg(format!("ControlPath={}", control_path.display()))
            .args(["--", self.target.ssh_destination().as_str()])
    }

    pub fn path_preflight(&self, control_path: &Path) -> Option<(CommandSpec, &str)> {
        let path = self.target.remote_path()?;
        let spec = CommandSpec::new(ssh_program())
            .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"])
            .args(control_options(control_path))
            .args(["--", self.target.ssh_destination().as_str()])
            .arg(format!("test -d {}", quote_remote_path(path)));
        Some((spec, path))
    }
}

fn control_options(path: &Path) -> Vec<String> {
    vec![
        "-o".to_owned(),
        "ControlMaster=auto".to_owned(),
        "-o".to_owned(),
        format!("ControlPath={}", path.display()),
        "-o".to_owned(),
        "ControlPersist=no".to_owned(),
    ]
}

fn control_command(target: &RemoteTarget, control_path: &Path, operation: &[&str]) -> CommandSpec {
    CommandSpec::new(ssh_program())
        .arg("-S")
        .arg(control_path.display().to_string())
        .arg("-O")
        .args(operation.iter().copied())
        .args([
            "-o",
            "BatchMode=yes",
            "--",
            target.ssh_destination().as_str(),
        ])
}

fn control_helper(
    target: &RemoteTarget,
    control_path: &Path,
    ssh_flags: &[&str],
    helper: &str,
) -> CommandSpec {
    let snippet = format!(
        "{}; {}",
        remote_path_prefix(),
        target.exec_snippet_joined(
            &format!("rimz remote {helper} --dir"),
            &format!("rimz remote {helper} --session"),
            '=',
        ),
    );
    CommandSpec::new(ssh_program())
        .arg("-S")
        .arg(control_path.display().to_string())
        .args(["-o", "BatchMode=yes"])
        .args(ssh_flags.iter().copied())
        .args(["--", target.ssh_destination().as_str()])
        .arg(snippet)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TermPlan {
    Keep,
    Downgrade,
    Copy { name: String, source: String },
}

impl TermPlan {
    fn remote_setup(&self) -> String {
        match self {
            TermPlan::Keep => String::new(),
            TermPlan::Downgrade => "export TERM=xterm-256color; ".to_owned(),
            TermPlan::Copy { name, source } => format!(
                "export TERM=xterm-256color; \
                 printf '%s\\n' {source} | tic -x - >/dev/null 2>&1 && export TERM={name}; ",
                source = sh_quote(source),
                name = sh_quote(name),
            ),
        }
    }
}

fn term_needs_terminfo_copy(name: &str) -> bool {
    const UNIVERSAL: &[&str] = &[
        "xterm",
        "xterm-color",
        "xterm-16color",
        "xterm-256color",
        "screen",
        "screen-256color",
        "tmux",
        "tmux-256color",
        "vt100",
        "vt102",
        "vt220",
        "ansi",
        "linux",
        "dumb",
    ];
    !UNIVERSAL.contains(&name)
}

pub fn term_plan_from(
    term: Option<&str>,
    infocmp: impl FnOnce(&str) -> Option<String>,
) -> TermPlan {
    let Some(name) = term.filter(|term| !term.is_empty()) else {
        return TermPlan::Keep;
    };
    if !term_needs_terminfo_copy(name) {
        return TermPlan::Keep;
    }
    match infocmp(name) {
        Some(source) if !source.trim().is_empty() => TermPlan::Copy {
            name: name.to_owned(),
            source,
        },
        _ => TermPlan::Downgrade,
    }
}

fn guarded_snippet(plan: &SshAttachPlan, attempt: SshAttempt<'_>) -> String {
    let mut flags = String::from("--attach");
    if !plan.resume {
        flags.push_str(" --no-resume");
    }
    if let Some(mux) = plan.mux {
        flags.push_str(&format!(" --mux {mux}"));
    }
    let mut env_setup = String::new();
    env_setup.push_str(&format!(
        "export {REMOTE_LINEAGE_ENV}={}; ",
        sh_quote(&plan.lineage)
    ));
    if plan.supervised {
        env_setup.push_str(&format!("export {REMOTE_SUPERVISED_ENV}=1; "));
    }
    env_setup.push_str(&format!(
        "export {REMOTE_CLIENT_VERSION_ENV}={}; ",
        sh_quote(crate::build_id::VERSION)
    ));
    if plan.force_version {
        env_setup.push_str(&format!("export {REMOTE_FORCE_VERSION_ENV}=1; "));
    }
    if attempt.reconnect {
        env_setup.push_str(&format!("export {REMOTE_RECONNECT_ENV}=1; "));
    }
    if attempt.outer_scroll_bracket {
        env_setup.push_str(&format!("export {OUTER_SCROLL_BRACKET_ENV}=1; "));
    }
    if plan.truecolor {
        env_setup.push_str("export COLORTERM=truecolor; ");
    }
    env_setup.push_str(&client_size_env_setup(plan.client_size));
    env_setup.push_str(&plan.term.remote_setup());
    remote_exec_snippet(
        plan.target.host_display(),
        &env_setup,
        &remote_path_guard(&plan.target),
        &plan.target.exec_snippet(
            &format!("rimz start {flags} --"),
            &format!("rimz attach {flags} --"),
        ),
    )
}

fn remote_path_guard(target: &RemoteTarget) -> String {
    let Some(path) = target.remote_path() else {
        return String::new();
    };
    let arg = quote_remote_path(path);
    let missing = sh_quote(&format!(
        "remote path does not exist on {}: {path}; check the target with `rimz remote list`, then correct the alias or remote path",
        target.host_display()
    ));
    format!("test -d {arg} || {{ echo {missing} >&2; exit {REMOTE_PATH_MISSING_EXIT}; }}; ")
}

fn client_size_env_setup(client_size: Option<(u16, u16)>) -> String {
    client_size.map_or_else(String::new, |(cols, rows)| {
        format!("export {CLIENT_SIZE_ENV}={cols}x{rows}; ")
    })
}

fn remote_exec_snippet(
    host_display: &str,
    env_setup: &str,
    path_guard: &str,
    rimz_command: &str,
) -> String {
    let not_found = sh_quote(&format!(
        "rimz not found on {host_display} — run `rimz remote setup <alias-or-host>` locally, or install rimz manually",
    ));
    format!(
        "{}; \
         command -v rimz >/dev/null 2>&1 || {{ echo {not_found} >&2; exit {code}; }}; \
         {path_guard}{env_setup}{rimz_command}",
        remote_path_prefix(),
        code = REMOTE_RIMZ_MISSING_EXIT,
    )
}

fn remote_path_prefix() -> &'static str {
    "PATH=\"$HOME/.cargo/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\""
}

fn sh_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn normalize_tilde(target: &str) -> String {
    if target == "~" {
        "$HOME".to_owned()
    } else if let Some(rest) = target.strip_prefix("~/") {
        format!("$HOME/{rest}")
    } else {
        target.to_owned()
    }
}

fn quote_remote_path(path: &str) -> String {
    match path.strip_prefix("$HOME") {
        Some("") => "\"$HOME\"".to_owned(),
        Some(rest) if rest.starts_with('/') => format!("\"$HOME\"{}", sh_quote(rest)),
        _ if path.starts_with('/') => sh_quote(path),
        _ => format!("\"$HOME\"/{}", sh_quote(path)),
    }
}

pub fn display_ssh_command(spec: &CommandSpec) -> String {
    let mut out = display_word(&spec.program);
    for arg in &spec.args {
        out.push(' ');
        out.push_str(&display_word(arg));
    }
    out
}

fn display_word(word: &str) -> String {
    let bare = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c));
    if bare {
        word.to_owned()
    } else {
        sh_quote(word)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub gatetime: Duration,
    pub backoff_cap: Duration,
    pub reachable_retry: Duration,
    pub flat_window: Duration,
    pub master_connect_timeout: Duration,
    pub master_deadline: Duration,
    pub control_check_timeout: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            gatetime: Duration::from_secs(30),
            backoff_cap: Duration::from_secs(30),
            reachable_retry: Duration::from_secs(2),
            flat_window: Duration::from_secs(3 * 60),
            master_connect_timeout: Duration::from_secs(5),
            master_deadline: Duration::from_secs(30),
            control_check_timeout: Duration::from_millis(500),
        }
    }
}

impl ReconnectPolicy {
    pub fn from_env() -> Self {
        Self::from_env_with(|key| crate::utils::env::var(key).ok())
    }

    fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Self {
        let env_ms = |key: &str| parse_ms(&get(key)?);
        let defaults = Self::default();
        Self {
            gatetime: env_ms("RIMZ_REMOTE_GATETIME_MS").unwrap_or(defaults.gatetime),
            backoff_cap: env_ms("RIMZ_REMOTE_BACKOFF_CAP_MS").unwrap_or(defaults.backoff_cap),
            reachable_retry: env_ms("RIMZ_REMOTE_REACHABLE_RETRY_MS")
                .unwrap_or(defaults.reachable_retry),
            flat_window: env_ms("RIMZ_REMOTE_FLAT_WINDOW_MS").unwrap_or(defaults.flat_window),
            master_connect_timeout: env_ms("RIMZ_REMOTE_MASTER_CONNECT_MS")
                .unwrap_or(defaults.master_connect_timeout),
            master_deadline: env_ms("RIMZ_REMOTE_MASTER_TIMEOUT_MS")
                .unwrap_or(defaults.master_deadline),
            control_check_timeout: env_ms("RIMZ_REMOTE_CONTROL_CHECK_MS")
                .unwrap_or(defaults.control_check_timeout),
        }
    }

    fn reachable_delay(&self, wait_age: Duration) -> Duration {
        if wait_age < self.flat_window {
            return self.reachable_retry.min(self.backoff_cap);
        }
        let minutes_past_window = wait_age.saturating_sub(self.flat_window).as_secs() / 60;
        let exponent = u32::try_from(minutes_past_window)
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        backoff(exponent, self.reachable_retry, self.backoff_cap)
    }

    fn unreachable_delay(&self, failures: u32) -> Duration {
        let seconds = match failures {
            0..=9 => u64::from(failures) + 1,
            10 => 20,
            _ => 30,
        };
        Duration::from_secs(seconds).min(self.backoff_cap)
    }
}

pub fn transport_failure(summary: &str) -> bool {
    let summary = summary.to_ascii_lowercase();
    [
        "timed out",
        "connection refused",
        "no route to host",
        "network is unreachable",
        "could not resolve hostname",
        "temporary failure in name resolution",
        "connection reset",
    ]
    .iter()
    .any(|needle| summary.contains(needle))
}

pub fn ssh_error_summary(stderr: &str) -> Option<String> {
    let line = stderr.lines().rev().find(|line| !line.trim().is_empty())?;
    Some(summarize_ssh_line(line))
}

pub fn attach_error_summary(stderr: &str) -> Option<String> {
    let line = stderr.lines().rev().find(|line| {
        let line = line.trim();
        !line.is_empty() && !is_ssh_close_notice(line)
    })?;
    let lower = line.to_ascii_lowercase();
    if lower.contains("mux_client")
        || lower.contains("read from master failed")
        || lower.contains("control socket connect")
    {
        return Some("SSH control connection dropped".to_owned());
    }
    Some(summarize_ssh_line(line))
}

pub fn attach_interrupted(exit_code: Option<i32>, stderr: &str) -> bool {
    exit_code == Some(SSH_TRANSPORT_EXIT)
        && stderr
            .lines()
            .any(|line| line.trim() == "Killed by signal 2.")
}

fn is_ssh_close_notice(line: &str) -> bool {
    (line.starts_with("Connection to ") || line.starts_with("Shared connection to "))
        && (line.ends_with(" closed.") || line.ends_with(" closed by remote host."))
}

fn summarize_ssh_line(line: &str) -> String {
    use unicode_width::UnicodeWidthChar as _;

    const MAX_CELLS: usize = 80;
    let line = line.trim().strip_prefix("ssh: ").unwrap_or(line.trim());
    let width = line
        .chars()
        .map(|ch| ch.width().unwrap_or(0))
        .sum::<usize>();
    if width <= MAX_CELLS {
        return line.to_owned();
    }
    let mut used = 0;
    let mut summary = line
        .chars()
        .take_while(|ch| {
            let next = used + ch.width().unwrap_or(0);
            if next > MAX_CELLS - 1 {
                return false;
            }
            used = next;
            true
        })
        .collect::<String>();
    summary.push('…');
    summary
}

fn parse_ms(raw: &str) -> Option<Duration> {
    raw.parse::<u64>().ok().map(Duration::from_millis)
}

fn env_ms(key: &str) -> Option<Duration> {
    parse_ms(&crate::utils::env::var(key).ok()?)
}

fn env_interval_ms(key: &str, default: Duration) -> Option<Duration> {
    match env_ms(key) {
        Some(ms) if ms.is_zero() => None,
        Some(ms) => Some(ms),
        None => Some(default),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    CleanExit,
    Fatal { code: i32 },
    Retry,
    Reattach,
}

#[derive(Default)]
pub struct ReconnectState {
    established: bool,
}

impl ReconnectState {
    pub fn settle(
        &mut self,
        exit_code: Option<i32>,
        established: bool,
        evidence: Option<(bool, bool)>,
    ) -> Verdict {
        if established {
            self.established = true;
        }
        match exit_code {
            Some(0) => Verdict::CleanExit,
            Some(
                code @ (REMOTE_RIMZ_MISSING_EXIT
                | REMOTE_VERSION_SKEW_EXIT
                | REMOTE_VERSION_INCOMPATIBLE_EXIT
                | REMOTE_PATH_MISSING_EXIT),
            ) => Verdict::Fatal { code },
            Some(REMOTE_SESSION_LOST_EXIT) => Verdict::CleanExit,
            Some(SSH_TRANSPORT_EXIT) if self.established => match evidence {
                Some((true, _)) => Verdict::CleanExit,
                _ => Verdict::Retry,
            },
            Some(_)
                if self.established
                    && evidence.is_some_and(|(control_alive, _)| !control_alive) =>
            {
                Verdict::Retry
            }
            Some(_)
                if evidence.is_some_and(|(control_alive, lived_past_gatetime)| {
                    control_alive && lived_past_gatetime
                }) =>
            {
                Verdict::Reattach
            }
            Some(code) => Verdict::Fatal { code },
            None => Verdict::Fatal { code: 1 },
        }
    }

    pub fn settle_zombie_kill(&mut self) {
        self.established = true;
    }
}

pub fn backoff(failures: u32, base: Duration, cap: Duration) -> Duration {
    let factor = 2u32.saturating_pow(failures.min(16));
    base.saturating_mul(factor).min(cap)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
