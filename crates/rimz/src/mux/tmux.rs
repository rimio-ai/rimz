//! tmux `MuxBackend` implementation.
//!
//! Every command runs `tmux -S <socket> -u <verb> ...` against one RimZ-owned
//! server per runtime domain ([`managed_server_socket_path`]), holding one
//! session per workspace. The socket is always set, so no command can reach
//! the user's default server; integration tests point it at a private path
//! with [`TmuxBackend::with_socket`].
//!
//! Caveats live in `docs/internals/multiplexers.md` under "tmux backend
//! caveats" — namely that the managed sidebar pane is the channel of record.

mod backend;
mod keymap;
mod layout;
mod options;
mod parse;
mod presence;
mod status;
mod window;

#[cfg(test)]
pub(crate) use parse::parse_client_view;
pub use presence::{ControlLine, PresenceWatch, TmuxLayoutPane};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use options::{
    stack_hook_commands, tmux_extended_key_bindings, tmux_server_options, tmux_session_options,
    tmux_terminal_features_commands, tmux_window_options, window_option_argv,
};
use parse::parse_terminal_features;

use super::{CommandSpec, MuxBackend, MuxErr, Result};
use crate::config::{MultiplexerConfig, TmuxPaneBorderStatus};

#[derive(Debug, Default, PartialEq, Eq)]
struct ScriptLine {
    completed: bool,
    stdout: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ScriptOutput {
    lines: Vec<ScriptLine>,
    stderr: String,
}

fn parse_script_output(
    stdout: &str,
    stderr: &str,
    line_count: usize,
) -> std::result::Result<ScriptOutput, String> {
    if !stdout.lines().any(|line| line == "__rimz_script_begin_0__") {
        let reason = if stderr.is_empty() { stdout } else { stderr };
        return Err(reason.to_owned());
    }
    let mut output = ScriptOutput {
        lines: (0..line_count).map(|_| ScriptLine::default()).collect(),
        stderr: stderr.to_owned(),
    };
    let mut current = None;
    for raw in stdout.split_inclusive('\n') {
        let line = raw.trim_end_matches('\n');
        if let Some(index) = line
            .strip_prefix("__rimz_script_begin_")
            .and_then(|index| index.strip_suffix("__"))
            .and_then(|index| index.parse::<usize>().ok())
            .filter(|index| *index < line_count)
        {
            current = Some(index);
        } else if let Some(index) = line
            .strip_prefix("__rimz_script_end_")
            .and_then(|index| index.strip_suffix("__"))
            .and_then(|index| index.parse::<usize>().ok())
            .filter(|index| Some(*index) == current)
        {
            output.lines[index].completed = true;
            current = None;
        } else if let Some(index) = current {
            output.lines[index].stdout.push_str(raw);
        }
    }
    Ok(output)
}

/// Minimum tmux version that supports the room options RimZ applies across all
/// supported hosts: `extended-keys-format` (3.5) and `allow-passthrough` (3.3).
pub const MIN_TMUX_VERSION: (u32, u32, u32) = (3, 5, 0);

/// The tmux server socket RimZ addresses by default:
/// `${TMUX_TMPDIR:-/tmp}/tmux-<uid>/default`.
///
/// Reports the default socket the local backend uses; a `-S` override
/// (test-only today) is not reflected.
pub fn default_server_socket_path() -> PathBuf {
    let tmpdir = crate::utils::env::var_os("TMUX_TMPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    default_server_socket_path_from(&tmpdir, nix::unistd::Uid::current().as_raw())
}

pub fn server_log_file() -> Option<PathBuf> {
    let own_uid = crate::proc::own_uid()?;
    let mut procs = crate::proc::list_processes();
    procs.sort_by_key(|process| process.pid);
    procs
        .into_iter()
        .filter(|process| process.real_uid == own_uid)
        .filter(|process| super::binaries::is_tmux_server_cmdline(&process.cmdline))
        .find_map(|process| {
            let path =
                crate::proc::cwd(process.pid)?.join(format!("tmux-server-{}.log", process.pid));
            path.is_file().then_some(path)
        })
}

pub(crate) fn default_server_socket_path_from(tmpdir: &Path, uid: u32) -> PathBuf {
    tmpdir.join(format!("tmux-{uid}")).join("default")
}

pub(crate) fn managed_server_socket_dir_under(runtime_root: &Path) -> PathBuf {
    crate::disk::paths::runtime_rimz_root_under(runtime_root).join("tmux")
}

/// The one RimZ-owned tmux server endpoint for this runtime domain.
///
/// Every managed tmux command addresses this socket, so any caller
/// reconstructs the same endpoint without a workspace or [`RuntimePaths`]
/// argument. One server holds one session per workspace, which keeps `%pane`
/// ids unambiguous across RimZ and keeps server-global options and root key
/// bindings off the user's own tmux server.
///
/// Deriving it from the resolved runtime root also gives sandboxes and tests
/// their own server for free: a disposable `XDG_RUNTIME_DIR` yields a
/// different socket and therefore a different daemon.
///
/// [`RuntimePaths`]: crate::disk::paths::RuntimePaths
pub fn managed_server_socket_path() -> PathBuf {
    crate::disk::paths::runtime_rimz_root()
        .join("tmux")
        .join("server")
}

/// The managed endpoint for an explicit runtime domain. Socket identity and
/// the environment stamped into managed sessions derive from this one root, so
/// a server's sessions can never disagree with the socket addressing them.
pub fn managed_server_socket_path_under(runtime_root: &Path) -> PathBuf {
    managed_server_socket_dir_under(runtime_root).join("server")
}

/// A RimZ session left on the user's default tmux server by a release that
/// predates the managed endpoint.
///
/// It shares this room's store while its panes are unreachable from the
/// managed server, so it is reported before birth or attach with the exact
/// command that retires it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacySessionConflict {
    pub session: String,
    pub socket: PathBuf,
}

impl LegacySessionConflict {
    /// The one command that resolves this conflict. Scoped to the session, so
    /// unrelated sessions on the default server survive.
    pub fn recovery_command(&self) -> String {
        format!(
            "tmux -S {} kill-session -t {}",
            self.socket.display(),
            self.session
        )
    }
}

/// Look for `session` on the legacy default server, read-only.
///
/// `has-session` against an absent server exits non-zero without starting one,
/// so probing cannot resurrect a default daemon on a host that has none. Only
/// an exact name match counts as a conflict: RimZ owns nothing else there.
pub fn legacy_session_conflict(session: &str) -> Option<LegacySessionConflict> {
    let socket = default_server_socket_path();
    if socket == managed_server_socket_path() {
        return None;
    }
    let status = tmux_cmd(&socket)
        .args(["has-session", "-t", session])
        .output_raw_with_timeout(super::command::LIST_SESSIONS_TIMEOUT)
        .ok()?;
    status.status.success().then(|| LegacySessionConflict {
        session: session.to_owned(),
        socket,
    })
}

/// `tmux -S <socket> -u` run from a cwd that cannot vanish, with any inherited
/// `$TMUX` cleared and the user's `TMPDIR` restored. The one place a managed
/// tmux argv is built.
pub(crate) fn tmux_cmd(socket: &Path) -> CommandSpec {
    #[cfg(test)]
    let program = "tmux";
    #[cfg(not(test))]
    let program = {
        static TMUX: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        TMUX.get_or_init(|| {
            crate::utils::env::which("tmux")
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "tmux".to_owned())
        })
        .as_str()
    };
    CommandSpec::new(program)
        .args(["-S".to_owned(), socket.to_string_lossy().into_owned()])
        .args(["-u"])
        .redact_arg_in_errors(1, "server")
        .cwd(MANAGED_SERVER_CWD)
        .env_remove("TMUX")
        .restore_user_tmpdir(
            crate::utils::env::var(crate::child_process::USER_TMPDIR_ENV)
                .ok()
                .as_deref(),
            crate::utils::env::var(crate::child_process::TEMP_ROOT_KEYS_ENV)
                .ok()
                .as_deref(),
        )
}

/// Base command addressing the managed server, for the readers outside the
/// backend — doctor, pane bandwidth, the pixel probe, uninstall.
///
/// Use this rather than `CommandSpec::new("tmux")`: a bare argv reaches the
/// user's default server, where RimZ owns nothing. `cargo xtask invariants`
/// enforces this.
pub fn managed_cmd() -> CommandSpec {
    tmux_cmd(&managed_server_socket_path())
}

/// Extract the server socket from tmux's `socket,pid,index` environment value.
pub(super) fn socket_path_from_tmux_var(value: &str) -> Option<PathBuf> {
    let socket = value.split(',').next()?.trim();
    (!socket.is_empty()).then(|| PathBuf::from(socket))
}

/// Bundle reported by `rimz doctor` when the active backend is tmux.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TmuxCapabilities {
    pub binary_version: String,
    pub parsed_version: Option<(u32, u32, u32)>,
    pub meets_min_version: bool,
    pub popup_supported: bool,
}

/// Probe the installed tmux. Cheap: one `tmux -V` call.
pub fn capabilities() -> Result<TmuxCapabilities> {
    let raw = TmuxBackend::default().version()?;
    let parsed = parse_version(&raw);
    let meets_min_version = parsed.is_some_and(|v| v >= MIN_TMUX_VERSION);
    Ok(TmuxCapabilities {
        binary_version: raw,
        parsed_version: parsed,
        meets_min_version,
        popup_supported: meets_min_version,
    })
}

/// Parse `"tmux 3.5a"` (and tolerant of leading/trailing whitespace and the
/// alphabetic patch-letter suffix tmux uses for point releases).
pub(crate) fn parse_version(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim();
    let after_prefix = trimmed.strip_prefix("tmux ").unwrap_or(trimmed);
    let head = after_prefix
        .split(|c: char| c.is_whitespace())
        .next()?
        .trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let mut parts = head.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

/// Working directory for every managed tmux client.
///
/// A tmux server inherits its cwd from the client that births it. Since tmux
/// 3.7, `spawn.c` honours a pane's `-c` only when `getcwd()` on the server
/// succeeds, so a deleted server cwd strands every later pane there. Earlier
/// releases honour `-c` regardless of the server's cwd.
///
/// `/` cannot be deleted or unmounted, so birth and rebirth always start from
/// a readable cwd. The Zellij plugin host forks from `/` for the same reason.
const MANAGED_SERVER_CWD: &str = "/";

// tmux 3.6 builds with systemd can spend about a second in `StartTransientUnit`
// before the child chdirs, so give a mismatching cwd seconds to converge.
const BIRTH_CWD_POLL_TIMEOUT: Duration = Duration::from_secs(3);
const BIRTH_CWD_POLL_STEP: Duration = Duration::from_millis(25);

const PANE_KIND_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct TmuxBackend {
    /// The tmux server socket every command addresses. Always set: the managed
    /// endpoint by default, a private path under test.
    socket: PathBuf,
    /// Memoized `tmux -V` stdout ([`MuxBackend::version`]).
    version: std::sync::OnceLock<String>,
    #[cfg(test)]
    pub(crate) program: Option<PathBuf>,
}

/// The freshness a sidebar geometry request needs, in Unix milliseconds.
#[derive(Clone, Copy, Debug)]
pub enum WidthRequest {
    Backstop { deadline_ms: u64, max_age: Duration },
    After(u64),
    Fresh(u64),
}

impl WidthRequest {
    fn accepts(self, started_at_ms: u64) -> bool {
        match self {
            Self::Backstop {
                deadline_ms,
                max_age,
            } => Duration::from_millis(deadline_ms.saturating_sub(started_at_ms)) < max_age,
            Self::After(floor) => started_at_ms > floor,
            Self::Fresh(requested_at_ms) => started_at_ms >= requested_at_ms,
        }
    }
}

/// One session-wide width attempt, shared under the room plane's geometry mutex.
#[derive(Debug, Default)]
pub struct WidthMemo {
    backend: TmuxBackend,
    sample: Option<WidthSample>,
}

#[derive(Debug)]
struct WidthSample {
    started_at_ms: u64,
    widths: Result<HashMap<crate::PaneId, u16>>,
}

/// tmux per-keypress sidebar resize step, in columns. Zellij has no CLI
/// column amount — its step is Zellij's own ~5%-of-view increment.
const SIDEBAR_RESIZE_STEP_COLS: u16 = 2;

impl WidthMemo {
    pub fn new(backend: TmuxBackend) -> Self {
        Self {
            backend,
            sample: None,
        }
    }

    pub fn step(
        &mut self,
        session: &str,
        pane: &crate::PaneId,
        request: WidthRequest,
    ) -> Result<super::WidthStep> {
        super::ensure_pane_backend(pane, crate::MuxName::Tmux)?;
        let now_ms = crate::utils::time::unix_now_ms();
        // A fixed event floor must not pin a failed baseline probe forever.
        if self.sample.as_ref().is_none_or(|sample| {
            sample.started_at_ms > now_ms
                || !request.accepts(sample.started_at_ms)
                || (matches!(request, WidthRequest::After(_)) && sample.widths.is_err())
        }) {
            let widths = self.backend.session_pane_geometries(session).map(|panes| {
                panes
                    .into_iter()
                    .map(|pane| {
                        (
                            crate::PaneId::from_parts(crate::MuxName::Tmux, pane.pane_id),
                            u16::try_from(pane.window_width).unwrap_or(0),
                        )
                    })
                    .collect()
            });
            self.sample = Some(WidthSample {
                started_at_ms: now_ms,
                widths,
            });
        }
        let view_cols = match self.sample.as_ref().map(|sample| &sample.widths) {
            Some(Ok(widths)) => widths.get(pane).copied().unwrap_or_else(|| {
                self.backend
                    .window_width(pane.raw())
                    .and_then(|cols| u16::try_from(cols).ok())
                    .unwrap_or(0)
            }),
            _ => 0,
        };
        Ok(super::WidthStep {
            cols: SIDEBAR_RESIZE_STEP_COLS,
            stop_step_cols: 1,
            exact: true,
            view_cols,
            fullscreen_active: None,
        })
    }
}

impl Default for TmuxBackend {
    fn default() -> Self {
        Self::with_socket(managed_server_socket_path())
    }
}

impl TmuxBackend {
    pub fn with_socket(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            version: std::sync::OnceLock::new(),
            #[cfg(test)]
            program: None,
        }
    }

    /// Base `CommandSpec`: `tmux -S <socket> -u`, run from a cwd that cannot
    /// vanish and without an inherited `$TMUX`.
    ///
    /// Clearing `$TMUX` keeps an ambient session from capturing a managed
    /// command — [`CommandSpec::env`] adds to the inherited environment, so a
    /// `rimz` invoked from inside some other tmux would otherwise leak that
    /// endpoint into commands meant for the managed one.
    ///
    /// Creates nothing. tmux answers a read identically whether the socket's
    /// directory is absent or merely empty (`error connecting to <path> (No
    /// such file or directory)`), so only birth needs that directory, and
    /// [`Self::ensure_endpoint_ready`] prepares it there. Keeping it out of
    /// here is what lets a read-only caller — `rimz doctor` above all — probe
    /// tmux without touching the runtime tree.
    fn cmd(&self) -> CommandSpec {
        let spec = tmux_cmd(&self.socket);
        #[cfg(test)]
        let spec = {
            let mut spec = spec;
            if let Some(program) = &self.program {
                spec.program = program.to_string_lossy().into_owned();
            }
            spec
        };
        spec
    }

    /// Publish the provider kind used by RimZ-owned border labels.
    ///
    /// The agent launch waits on this cosmetic write, so a wedged server costs
    /// it at most `PANE_KIND_TIMEOUT`.
    pub fn set_pane_kind(&self, pane: &crate::PaneId, kind: &crate::ids::AgentKind) -> Result<()> {
        super::ensure_pane_backend(pane, crate::MuxName::Tmux)?;
        self.cmd()
            .args([
                "set-option",
                "-p",
                "-t",
                pane.raw(),
                "@rimz_kind",
                kind.as_str(),
            ])
            .run_with_timeout(PANE_KIND_TIMEOUT)?;
        Ok(())
    }

    /// Fail fast when the managed endpoint cannot be addressed.
    ///
    /// Birth is the one entry point that needs the socket directory, so it owns
    /// the precondition and reports the real reason here instead of letting
    /// tmux fail obscurely later.
    pub(super) fn ensure_endpoint_ready(&self) -> Result<()> {
        let Some(parent) = self.socket.parent() else {
            return Ok(());
        };
        crate::disk::paths::ensure_private_runtime_dir(parent).map_err(|err| MuxErr::Output {
            program: "tmux".to_owned(),
            reason: format!(
                "cannot prepare the RimZ tmux socket directory {}: {err}",
                parent.display()
            ),
        })?;
        // tmux previously opted out of an AF_UNIX budget check because its own
        // socket directory is short and RimZ did not choose the path. RimZ owns
        // this path now, so a long runtime root can overflow the limit.
        crate::sock::validate_socket_path(&self.socket).map_err(|err| MuxErr::Output {
            program: "tmux".to_owned(),
            reason: err.to_string(),
        })?;
        Ok(())
    }

    /// Prove the server honoured `-c` for a session this call just created.
    ///
    /// Since tmux 3.7, the pane's `chdir` only happens while `getcwd()` on the
    /// server succeeds, so a deleted server cwd silently strands every later
    /// pane there. Before 3.7, the pane honours `-c` after the fork regardless
    /// of the server's cwd, so an early read can show the server's own directory.
    /// Re-read non-empty mismatches until the path matches, reads empty, or the
    /// bound passes; a stranding server never converges.
    ///
    /// Reading the birth pane back tests placement directly and portably:
    /// inspecting the daemon's live cwd is unavailable on some hosts and only a
    /// proxy for what actually matters.
    pub(super) fn verify_birth_cwd(&self, session: &str, requested: &Path) -> Result<()> {
        self.verify_birth_cwd_within(session, requested, BIRTH_CWD_POLL_TIMEOUT)
    }

    fn verify_birth_cwd_within(
        &self,
        session: &str,
        requested: &Path,
        timeout: Duration,
    ) -> Result<()> {
        let mut deadline = None;
        let actual = loop {
            let output = self
                .cmd()
                .args([
                    "display-message",
                    "-p",
                    "-t",
                    session,
                    "-F",
                    "#{pane_current_path}",
                ])
                .output_raw_with_timeout(super::command::LIST_SESSIONS_TIMEOUT)?;
            let actual = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            // An unreadable answer is unknown, not unsafe: birth already succeeded,
            // and refusing on a probe that could not speak would strand hosts whose
            // tmux reports nothing here.
            if actual.is_empty() || Path::new(&actual) == requested {
                return Ok(());
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break actual;
            }
            // A slow first read must not spend the convergence window.
            deadline.get_or_insert_with(|| Instant::now() + timeout);
            std::thread::sleep(BIRTH_CWD_POLL_STEP);
        };
        Err(MuxErr::ServerCwdUnusable {
            session: session.to_owned(),
            requested: requested.to_path_buf(),
            actual: PathBuf::from(actual),
            socket: self.socket.clone(),
        })
    }

    /// Run several tmux commands in one client invocation.
    fn batch(&self, commands: &[Vec<String>]) -> Result<()> {
        if commands.is_empty() {
            return Ok(());
        }
        self.batch_spec(commands).run().map(|_| ())
    }

    /// Run independent command groups over stdin. Markers retain each line's
    /// output and completion even when another line fails. Err means no line
    /// began, or validation, spawn, transport, or the command deadline failed.
    fn run_script(&self, lines: &[Vec<Vec<String>>]) -> Result<ScriptOutput> {
        if lines.is_empty() {
            return Ok(ScriptOutput::default());
        }
        let mut script = String::new();
        for (index, commands) in lines.iter().enumerate() {
            script.push_str(&format!(
                "'display-message' '-p' '__rimz_script_begin_{index}__' ; "
            ));
            for command in commands {
                for (word_index, word) in command.iter().enumerate() {
                    if word.contains(['\n', '\r']) {
                        return Err(MuxErr::Output {
                            program: "tmux".into(),
                            reason: "script word contains a line break".into(),
                        });
                    }
                    if word_index > 0 {
                        script.push(' ');
                    }
                    script.push('\'');
                    script.push_str(&word.replace('\'', "'\\''"));
                    script.push('\'');
                }
                script.push_str(" ; ");
            }
            script.push_str(&format!(
                "'display-message' '-p' '__rimz_script_end_{index}__'\n"
            ));
        }
        let spec = self
            .cmd()
            .args(["source-file", "-"])
            .stdin_bytes(script.into_bytes());
        let output = spec.output_raw_with_timeout(super::command::COMMAND_TIMEOUT)?;
        let output = parse_script_output(
            &String::from_utf8_lossy(&output.stdout),
            &String::from_utf8_lossy(&output.stderr),
            lines.len(),
        )
        .map_err(|reason| spec.command_error(reason))?;
        if !output.stderr.is_empty() {
            tracing::debug!(stderr = %output.stderr, "tmux script reported per-line errors");
        }
        Ok(output)
    }

    pub(super) fn batch_spec(&self, commands: &[Vec<String>]) -> CommandSpec {
        let mut spec = self.cmd();
        for (index, command) in commands.iter().enumerate() {
            if index > 0 {
                spec = spec.arg(";");
            }
            spec = spec.args(command.iter().cloned());
        }
        spec
    }

    /// The session's first window index (`base-index`, default 0).
    pub(super) fn base_index(&self) -> String {
        self.cmd()
            .args(["show-options", "-gv", "base-index"])
            .run()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "0".to_owned())
    }

    /// Apply RimZ's tmux room options.
    pub fn apply_room_options(&self, session: &str, config: &MultiplexerConfig) -> Result<()> {
        let tmux = &config.tmux;
        let terminal_features = self
            .cmd()
            .args(["show-options", "-s", "terminal-features"])
            .run()?;
        let mut commands: Vec<Vec<String>> = Vec::new();
        for (key, value) in tmux_server_options(tmux) {
            commands.push(vec![
                "set-option".to_owned(),
                "-s".to_owned(),
                key.to_owned(),
                value,
            ]);
        }
        // tmux appends duplicate array entries, so fixed indices make these
        // writes idempotent while the repair commands purge leaked strays.
        commands.extend(tmux_terminal_features_commands(
            tmux,
            &parse_terminal_features(&terminal_features.stdout),
        ));
        for (key, value) in tmux_session_options(tmux) {
            commands.push(vec![
                "set-option".to_owned(),
                "-t".to_owned(),
                session.to_owned(),
                key.to_owned(),
                value,
            ]);
        }
        commands.extend(tmux_extended_key_bindings(tmux));
        commands.extend(stack_hook_commands());
        self.batch(&commands)?;
        self.apply_window_options(session, config)?;
        self.apply_status(session, config.status_bar);
        Ok(())
    }

    /// Compare window-scoped options in two reads, then script only differing
    /// keys, one independent line per window. A vanished window costs its line;
    /// room open fails only when windows were listed and none matched or applied.
    fn apply_window_options(&self, session: &str, config: &MultiplexerConfig) -> Result<()> {
        let mut options = tmux_window_options(&config.tmux, &config.theme);
        // Keep the free-form format last in the script's option values.
        options.sort_by_key(|(key, _)| *key == "pane-border-format");
        // Formats resolve pane-capable options through the active pane first.
        let (pane_keys, window_keys): (Vec<_>, Vec<_>) =
            options.iter().map(|(key, _)| *key).partition(|key| {
                matches!(
                    *key,
                    "allow-passthrough"
                        | "pane-border-status"
                        | "pane-border-lines"
                        | "pane-border-format"
                )
            });
        let inherited_keys: Vec<_> = options
            .iter()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| *key)
            .collect();
        let mut commands: Vec<Vec<String>> = inherited_keys
            .iter()
            .map(|key| vec!["show-options".into(), "-gwv".into(), (*key).into()])
            .collect();
        let mut format = "#{window_id}|".to_owned();
        if config.tmux.pane_border_status == TmuxPaneBorderStatus::Inherit {
            format.push_str("#{||:#{@rimz_borders},#{@rimz_stack_borders_owned}}");
        }
        for key in &window_keys {
            format.push('|');
            if *key == "aggressive-resize" {
                format.push_str("#{?aggressive-resize,on,off}");
            } else {
                format.push_str(&format!("#{{{key}}}"));
            }
        }
        commands.push(vec![
            "list-windows".into(),
            "-t".into(),
            session.into(),
            "-F".into(),
            format,
        ]);
        let output = self.batch_spec(&commands).run()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut rows = stdout.lines();
        let inherited: std::collections::BTreeMap<_, _> = inherited_keys
            .into_iter()
            .map(|key| (key, rows.next().unwrap_or_default()))
            .collect();
        let windows: Vec<_> = rows
            .map(|row| row.splitn(window_keys.len() + 2, '|').collect::<Vec<_>>())
            .collect();
        if windows
            .iter()
            .any(|fields| fields.len() != window_keys.len() + 2 || !fields[0].starts_with('@'))
        {
            return Err(MuxErr::Output {
                program: "tmux".into(),
                reason: "invalid window options listing".into(),
            });
        }
        let read_script: Vec<_> = windows
            .iter()
            .map(|fields| {
                pane_keys
                    .iter()
                    .map(|key| {
                        vec![
                            "show-options".into(),
                            "-wAv".into(),
                            "-t".into(),
                            fields[0].into(),
                            (*key).into(),
                        ]
                    })
                    .collect()
            })
            .collect();
        let read = self.run_script(&read_script)?;
        let mut script = Vec::new();
        let mut applied = 0usize;
        for (fields, line) in windows.iter().zip(&read.lines) {
            if !line.completed {
                continue;
            }
            let current: std::collections::BTreeMap<_, _> = window_keys
                .iter()
                .copied()
                .zip(fields[2..].iter().copied())
                .chain(
                    pane_keys.iter().copied().zip(
                        line.stdout
                            .strip_suffix('\n')
                            .unwrap_or(&line.stdout)
                            .splitn(pane_keys.len(), '\n'),
                    ),
                )
                .collect();
            if current.len() != options.len() {
                continue;
            }
            let mut commands: Vec<_> = options
                .iter()
                .filter(|(key, value)| {
                    value
                        .as_deref()
                        .unwrap_or_else(|| inherited.get(key).copied().unwrap_or_default())
                        != current.get(key).copied().unwrap_or_default()
                })
                .map(|(key, value)| window_option_argv(key, value.as_deref(), Some(fields[0])))
                .collect();
            if config.tmux.pane_border_status == TmuxPaneBorderStatus::Inherit && fields[1] == "1" {
                commands.extend(
                    [
                        "pane-border-status",
                        "pane-border-format",
                        "@rimz_borders",
                        "@rimz_stack_borders_owned",
                    ]
                    .map(|key| window_option_argv(key, None, Some(fields[0]))),
                );
            }
            if commands.is_empty() {
                applied += 1;
            } else {
                script.push(commands);
            }
        }
        match self.run_script(&script) {
            Ok(output)
                if !windows.is_empty()
                    && applied == 0
                    && !output.lines.iter().any(|line| line.completed) =>
            {
                Err(MuxErr::Output {
                    program: "tmux".into(),
                    reason: format!("{}{}", read.stderr, output.stderr),
                })
            }
            Err(err) if applied == 0 => Err(err),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
