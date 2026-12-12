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

use options::{room_option_commands, tmux_window_options, window_option_argv};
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

fn output_error(reason: impl std::fmt::Display) -> MuxErr {
    MuxErr::Output {
        program: "tmux".to_owned(),
        reason: reason.to_string(),
    }
}

fn quote_word(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

fn format_literal(value: &str) -> String {
    value.replace('#', "##")
}

fn join_commands(commands: &[Vec<String>]) -> String {
    commands
        .iter()
        .map(|command| {
            command
                .iter()
                .map(|word| quote_word(word))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join(" ; ")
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

pub const MIN_TMUX_VERSION: (u32, u32, u32) = (3, 5, 0);

fn default_server_socket_path() -> PathBuf {
    let tmpdir = crate::utils::env::var_os("TMUX_TMPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    default_server_socket_path_from(&tmpdir, nix::unistd::Uid::current().as_raw())
}

pub fn server_log_file() -> Option<PathBuf> {
    TmuxBackend::default().server_log_file()
}

fn default_server_socket_path_from(tmpdir: &Path, uid: u32) -> PathBuf {
    tmpdir.join(format!("tmux-{uid}")).join("default")
}

pub fn managed_server_socket_path() -> PathBuf {
    crate::disk::paths::runtime_rimz_root()
        .join("tmux")
        .join("server")
}

pub fn managed_server_socket_path_under(runtime_root: &Path) -> PathBuf {
    crate::disk::paths::runtime_rimz_root_under(runtime_root)
        .join("tmux")
        .join("server")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacySessionConflict {
    pub session: String,
    pub socket: PathBuf,
}

impl LegacySessionConflict {
    pub fn recovery_command(&self) -> String {
        format!(
            "tmux -S {} kill-session -t {}",
            self.socket.display(),
            self.session
        )
    }
}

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

pub(crate) fn tmux_cmd(socket: &Path) -> CommandSpec {
    let program = crate::utils::env::which_cached("tmux")
        .to_string_lossy()
        .into_owned();
    CommandSpec::new(program)
        .args(["-S".to_owned(), socket.to_string_lossy().into_owned()])
        .args(["-u"])
        .redact_arg_in_errors(1, "server")
        .cwd(MANAGED_SERVER_CWD)
        .env_remove("TMUX")
        .restore_process_user_tmpdir()
        .track_mux_wait()
}

pub fn managed_cmd() -> CommandSpec {
    tmux_cmd(&managed_server_socket_path())
}

pub(super) fn socket_path_from_tmux_var(value: &str) -> Option<PathBuf> {
    let socket = value.split(',').next()?.trim();
    (!socket.is_empty()).then(|| PathBuf::from(socket))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TmuxCapabilities {
    pub binary_version: String,
    pub parsed_version: Option<(u32, u32, u32)>,
    pub meets_min_version: bool,
    pub popup_supported: bool,
}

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

const MANAGED_SERVER_CWD: &str = "/";

const BIRTH_CWD_POLL_TIMEOUT: Duration = Duration::from_secs(3);
const BIRTH_CWD_POLL_STEP: Duration = Duration::from_millis(25);

const COSMETIC_PANE_KIND_TIMEOUT: Duration = Duration::from_secs(2);
const TRAILING_FREEFORM_OPTION: &str = "pane-border-format";

#[derive(Debug)]
pub struct TmuxBackend {
    socket: PathBuf,
    version: std::sync::OnceLock<String>,
    #[cfg(test)]
    pub(crate) program: Option<PathBuf>,
}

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

    fn server_log_file(&self) -> Option<PathBuf> {
        self.socket.symlink_metadata().ok()?;
        let output = self
            .cmd()
            .args(["-N", "display-message", "-p", "#{pid}"])
            .output_raw_with_timeout(super::command::LIST_SESSIONS_TIMEOUT)
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let pid: u32 = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .ok()?;
        let path = crate::proc::cwd(pid)?.join(format!("tmux-server-{pid}.log"));
        path.is_file().then_some(path)
    }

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
            .run_with_timeout(COSMETIC_PANE_KIND_TIMEOUT)?;
        Ok(())
    }

    fn ensure_endpoint_ready(&self) -> Result<()> {
        let Some(parent) = self.socket.parent() else {
            return Ok(());
        };
        crate::disk::paths::ensure_private_runtime_dir(parent).map_err(|err| {
            output_error(format!(
                "cannot prepare the RimZ tmux socket directory {}: {err}",
                parent.display()
            ))
        })?;
        crate::sock::validate_socket_path(&self.socket).map_err(output_error)?;
        Ok(())
    }

    fn verify_birth_cwd(&self, session: &str, requested: &Path) -> Result<()> {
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
            if actual.is_empty() || Path::new(&actual) == requested {
                return Ok(());
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break actual;
            }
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

    fn batch(&self, commands: &[Vec<String>]) -> Result<()> {
        if commands.is_empty() {
            return Ok(());
        }
        self.batch_spec(commands).run().map(|_| ())
    }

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
                        return Err(output_error("script word contains a line break"));
                    }
                    if word_index > 0 {
                        script.push(' ');
                    }
                    script.push_str(&quote_word(word));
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

    fn batch_spec(&self, commands: &[Vec<String>]) -> CommandSpec {
        let mut spec = self.cmd();
        for (index, command) in commands.iter().enumerate() {
            if index > 0 {
                spec = spec.arg(";");
            }
            spec = spec.args(command.iter().cloned());
        }
        spec
    }

    fn base_index(&self) -> String {
        self.cmd()
            .args(["show-options", "-gv", "base-index"])
            .run()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "0".to_owned())
    }

    pub fn apply_room_options(&self, session: &str, config: &MultiplexerConfig) -> Result<()> {
        let terminal_features = self
            .cmd()
            .args(["show-options", "-s", "terminal-features"])
            .run()?;
        let commands = room_option_commands(
            session,
            &config.tmux,
            &parse_terminal_features(&terminal_features.stdout),
        );
        self.batch(&commands)?;
        self.apply_window_options(session, config)?;
        self.apply_status(session, config.status_bar);
        Ok(())
    }

    fn apply_window_options(&self, session: &str, config: &MultiplexerConfig) -> Result<()> {
        let mut options = tmux_window_options(&config.tmux, &config.theme);
        options.sort_by_key(|(key, _)| *key == TRAILING_FREEFORM_OPTION);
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
            return Err(output_error("invalid window options listing"));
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
                Err(output_error(format!("{}{}", read.stderr, output.stderr)))
            }
            Err(err) if applied == 0 => Err(err),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
