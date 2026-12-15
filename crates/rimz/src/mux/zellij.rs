mod backend;
mod background_plugins;
mod keymap;
mod layout;
mod pane_pid;
pub mod pane_topology;
mod parse;
mod presence;
mod raw_pane;
mod reap;
mod session;
mod session_index;
mod sidebar;
pub(in crate::mux) mod socket;
mod tab_owner;

#[doc(hidden)]
pub use pane_pid::ZellijPaneResolver;
pub(in crate::mux) use pane_pid::zellij_server_pid;
#[cfg(test)]
pub(crate) use parse::parse_client_view;
pub(crate) use presence::PresenceUpgrade;
#[cfg(any(test, feature = "testkit"))]
pub use presence::presence_plugin_build;
pub use presence::{ensure_presence_plugin_artifact, presence_plugin_path};
pub(crate) use session::PresenceProbe;

#[cfg(feature = "testkit")]
#[doc(hidden)]
pub fn background_plugins_for_test(raw: &str) -> kdl::KdlDocument {
    background_plugins::from_config(
        &raw.parse().expect("test config parses"),
        ZellijBackend::default().default_background_plugins(),
    )
}
pub(crate) use raw_pane::WidthMemo;
#[cfg(test)]
pub(crate) use raw_pane::take_width_derivations;
pub use reap::{ReapOutcome, reap_lineage_clients};
pub use socket::{ZellijSocketHeadroom, socket_headroom, socket_preflight};

use crate::utils::env;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::command::RefusalRetry;
use super::{CommandSpec, MuxBackend, MuxErr, Result};
use crate::config::ZellijConfig;

fn output_error(reason: impl std::fmt::Display) -> MuxErr {
    MuxErr::Output {
        program: "zellij".to_owned(),
        reason: reason.to_string(),
    }
}

pub const MIN_ZELLIJ_VERSION: (u32, u32, u32) = (0, 44, 2);

const MIN_NO_FOCUS_ZELLIJ_VERSION: (u32, u32, u32) = (0, 45, 0);

const MIN_SESSION_ID_ZELLIJ_VERSION: (u32, u32, u32) = (0, 46, 0);

const MIN_BARS_LINK_PLUGIN_ZELLIJ_VERSION: (u32, u32, u32) = (0, 46, 0);

const MIN_DETACHED_TAB_ZERO_FOCUS_ZELLIJ_VERSION: (u32, u32, u32) = (0, 46, 0);

const MIN_CLIENT_SCOPED_PLUGINS_ZELLIJ_VERSION: (u32, u32, u32) = (0, 46, 0);

const CLIENT_SCOPED_CACHED_CLIENTS_FRESH: Duration = Duration::from_secs(3);

const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(8);

const ZELLIJ_WRITE_CHUNK: usize = 8 * 1024;

pub(crate) const RECONCILE_LIST_TIMEOUT: Duration = Duration::from_secs(5);

const HEALTH_PROBE_RETRY_DELAY: Duration = Duration::from_millis(250);

fn health_probe_timeout() -> Duration {
    #[cfg(any(test, feature = "testkit"))]
    if let Some(ms) = env::var_os("RIMZ_TEST_ZELLIJ_HEALTH_PROBE_MS")
        .and_then(|value| value.to_str().and_then(|value| value.parse::<u64>().ok()))
    {
        return Duration::from_millis(ms);
    }
    HEALTH_PROBE_TIMEOUT
}

const TOPOLOGY_CACHE_POLL_STEP: Duration = Duration::from_millis(50);

const PRESENCE_RETIRE_PROOF_TIMEOUT: Duration = Duration::from_secs(5);

const TRANSIENT_EMPTY_ATTEMPTS: u32 = 5;
const TRANSIENT_EMPTY_RETRY_DELAY: Duration = Duration::from_millis(50);

const PREDISPATCH_REFUSAL_RERUNS: u32 = 5;
const PREDISPATCH_REFUSAL_DELAY: Duration = Duration::from_millis(100);

fn env_prefixed(env: &BTreeMap<String, String>, command: Vec<String>) -> Vec<String> {
    if env.is_empty() {
        return command;
    }
    let mut wrapped = Vec::with_capacity(command.len() + env.len() + 1);
    wrapped.push("env".to_owned());
    wrapped.extend(env.iter().map(|(key, value)| format!("{key}={value}")));
    wrapped.extend(command);
    wrapped
}

fn pane_short_name(argv: &[String]) -> Option<String> {
    Path::new(argv.first()?)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
}

const NEW_TAB_ATTEMPTS: u32 = 3;
const NEW_TAB_CONFIRM_WINDOW: Duration = Duration::from_millis(750);
const NEW_TAB_CONFIRM_STEP: Duration = Duration::from_millis(50);
const NEW_TAB_MATERIALIZE_WINDOW: Duration = Duration::from_secs(10);
const NEW_TAB_MATERIALIZE_STEP: Duration = Duration::from_millis(50);
const FOCUS_RESTORE_ATTEMPTS: u32 = 5;
const FOCUS_RESTORE_RETRY_DELAY: Duration = Duration::from_millis(50);

const PRESENCE_BOOT_PIPE: &str = "rimz_presence_boot";

const PRESENCE_TOPOLOGY_PIPE: &str = "rimz:dump_topology";

const PRESENCE_RETIRE_PIPE: &str = "rimz:retire";

const PRESENCE_FOCUS_PANE_PIPE: &str = "rimz:focus_pane";

const PRESENCE_PIPE_TIMEOUT: Duration = Duration::from_secs(2);

const SESSION_BIRTH_TIMEOUT: Duration = Duration::from_secs(60);

const SIDEBAR_LAYOUT_TIMEOUT: Duration = Duration::from_secs(10);

const MOUNT_POLL_TIMEOUT: Duration = Duration::from_secs(2);
const MOUNT_POLL_STEP: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ZellijCapabilities {
    pub binary_version: String,
    pub parsed_version: Option<(u32, u32, u32)>,
    pub meets_min_version: bool,
}

pub fn capabilities() -> Result<ZellijCapabilities> {
    let raw = ZellijBackend::default().version()?;
    let parsed = parse_version(&raw);
    Ok(ZellijCapabilities {
        meets_min_version: parsed.is_some_and(|v| v >= MIN_ZELLIJ_VERSION),
        binary_version: raw,
        parsed_version: parsed,
    })
}

pub fn log_file() -> PathBuf {
    env::temp_dir()
        .join(format!("zellij-{}", nix::unistd::Uid::current().as_raw()))
        .join("zellij-log")
        .join("zellij.log")
}

pub fn live_presence_plugin_ids(session_name: &str) -> Result<Vec<u32>> {
    ZellijBackend::default().live_presence_plugin_ids(session_name)
}

fn parse_version(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim();
    let after_prefix = trimmed.strip_prefix("zellij ").unwrap_or(trimmed);
    let mut parts = after_prefix
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?
        .split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZellijSessionOption {
    key: &'static str,
    value: ZellijOptionValue,
}

impl ZellijSessionOption {
    pub(super) fn setting(self) -> (&'static str, serde_json::Value) {
        let value = match self.value {
            ZellijOptionValue::Bool(value) => serde_json::json!(value),
            ZellijOptionValue::Int(value) => serde_json::json!(value),
            ZellijOptionValue::Word(value) => serde_json::json!(value),
        };
        (self.key, value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZellijOptionValue {
    Bool(bool),
    Int(u32),
    Word(&'static str),
}

impl ZellijOptionValue {
    fn kdl(self) -> String {
        match self {
            Self::Word(value) => format!("{value:?}"),
            _ => self.plugin_configuration(),
        }
    }

    fn plugin_configuration(self) -> String {
        match self {
            Self::Bool(value) => value.to_string(),
            Self::Int(value) => value.to_string(),
            Self::Word(value) => value.to_owned(),
        }
    }
}

pub fn zellij_session_options(config: &ZellijConfig) -> Vec<ZellijSessionOption> {
    use ZellijOptionValue::{Bool, Int, Word};

    let mut options = vec![
        ZellijSessionOption {
            key: "auto_layout",
            value: Bool(false),
        },
        ZellijSessionOption {
            key: "stacked_resize",
            value: Bool(true),
        },
        ZellijSessionOption {
            key: "stacked_pane_list",
            value: Bool(false),
        },
        ZellijSessionOption {
            key: "serialize_pane_viewport",
            value: Bool(false),
        },
        ZellijSessionOption {
            key: "mouse_click_through",
            value: Bool(config.mouse_click_through),
        },
        ZellijSessionOption {
            key: "focus_follows_mouse",
            value: Bool(config.focus_follows_mouse),
        },
        ZellijSessionOption {
            key: "session_serialization",
            value: Bool(config.session_serialization),
        },
        ZellijSessionOption {
            key: "disable_session_metadata",
            value: Bool(config.disable_session_metadata),
        },
    ];
    if let Some(value) = config.advanced_mouse_actions {
        options.push(ZellijSessionOption {
            key: "advanced_mouse_actions",
            value: Bool(value),
        });
    }
    if let Some(value) = config.mouse_hover_effects {
        options.push(ZellijSessionOption {
            key: "mouse_hover_effects",
            value: Bool(value),
        });
    }
    if let Some(value) = config.pane_frames {
        options.push(ZellijSessionOption {
            key: "pane_frames",
            value: Bool(value),
        });
    }
    if let Some(value) = config.on_force_close {
        options.push(ZellijSessionOption {
            key: "on_force_close",
            value: Word(value.as_str()),
        });
    }
    if let Some(value) = config.scroll_buffer_size {
        options.push(ZellijSessionOption {
            key: "scroll_buffer_size",
            value: Int(value),
        });
    }
    if let Some(value) = config.show_startup_tips {
        options.push(ZellijSessionOption {
            key: "show_startup_tips",
            value: Bool(value),
        });
    }
    if let Some(value) = config.show_release_notes {
        options.push(ZellijSessionOption {
            key: "show_release_notes",
            value: Bool(value),
        });
    }
    if let Some(value) = config.copy_clipboard {
        options.push(ZellijSessionOption {
            key: "copy_clipboard",
            value: Word(value.as_str()),
        });
    }
    if let Some(value) = config.copy_on_select {
        options.push(ZellijSessionOption {
            key: "copy_on_select",
            value: Bool(value),
        });
    }
    if let Some(value) = config.support_kitty_keyboard_protocol {
        options.push(ZellijSessionOption {
            key: "support_kitty_keyboard_protocol",
            value: Bool(value),
        });
    }
    if let Some(value) = config.osc8_hyperlinks {
        options.push(ZellijSessionOption {
            key: "osc8_hyperlinks",
            value: Bool(value),
        });
    }
    options
}

fn zellij_client_options_args(config: &ZellijConfig) -> Vec<String> {
    let mut args = vec!["--default-mode".to_owned(), "locked".to_owned()];
    for option in zellij_client_options(config) {
        args.extend([
            format!("--{}", option.key.replace('_', "-")),
            option.value.plugin_configuration(),
        ]);
    }
    args
}

pub(super) fn zellij_client_options(config: &ZellijConfig) -> Vec<ZellijSessionOption> {
    let mut options = Vec::new();
    if config.mouse_mode == Some(false) {
        options.push(ZellijSessionOption {
            key: "mouse_mode",
            value: ZellijOptionValue::Bool(false),
        });
    }
    if let Some(value) = config.support_kitty_keyboard_protocol {
        options.push(ZellijSessionOption {
            key: "support_kitty_keyboard_protocol",
            value: ZellijOptionValue::Bool(value),
        });
    }
    options
}

#[derive(Debug, Default)]
pub struct ZellijBackend {
    #[cfg(test)]
    socket_connect: Option<fn(&Path) -> std::io::Result<()>>,
    #[cfg(test)]
    socket_dir: Option<PathBuf>,
    runtime_dir: Option<PathBuf>,
    version: std::sync::OnceLock<String>,
    #[cfg(test)]
    program: Option<PathBuf>,
    #[cfg(test)]
    health_probe_timeout: Option<Duration>,
    #[cfg(test)]
    birth_timeout: Option<Duration>,
    #[cfg(test)]
    popup_reveal_timeout: Option<Duration>,
    #[cfg(test)]
    ambient_session: Option<String>,
}

fn zellij_binary() -> String {
    let program = env::var("RIMZ_ZELLIJ_BIN").unwrap_or_else(|_| "zellij".to_owned());
    env::which_cached(&program).to_string_lossy().into_owned()
}

impl ZellijBackend {
    fn health_probe_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(timeout) = self.health_probe_timeout {
            return timeout;
        }
        health_probe_timeout()
    }

    #[cfg(test)]
    fn with_health_probe_timeout_for_test(mut self, timeout: Duration) -> Self {
        self.health_probe_timeout = Some(timeout);
        self
    }

    fn birth_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(timeout) = self.birth_timeout {
            return timeout;
        }
        SESSION_BIRTH_TIMEOUT
    }

    #[cfg(test)]
    fn with_birth_timeout_for_test(mut self, timeout: Duration) -> Self {
        self.birth_timeout = Some(timeout);
        self
    }

    fn popup_reveal_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(timeout) = self.popup_reveal_timeout {
            return timeout;
        }
        super::COMMAND_TIMEOUT
    }

    #[cfg(test)]
    fn with_popup_reveal_timeout_for_test(mut self, timeout: Duration) -> Self {
        self.popup_reveal_timeout = Some(timeout);
        self
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn with_runtime_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            runtime_dir: Some(dir.into()),
            ..Self::default()
        }
    }

    #[cfg(test)]
    fn with_program_for_test(program: impl Into<PathBuf>) -> Self {
        Self {
            program: Some(program.into()),
            ..Self::default()
        }
    }

    #[cfg(test)]
    fn with_program_and_runtime_for_test(
        program: impl Into<PathBuf>,
        runtime_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            runtime_dir: Some(runtime_dir.into()),
            program: Some(program.into()),
            ..Self::default()
        }
    }

    #[cfg(test)]
    fn with_ambient_session_for_test(mut self, session: &str) -> Self {
        self.ambient_session = Some(session.to_owned());
        self
    }

    fn cmd(&self) -> CommandSpec {
        #[cfg(test)]
        let program = self
            .program
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(zellij_binary);
        #[cfg(not(test))]
        let program = zellij_binary();
        let mut spec = CommandSpec::new(program)
            .restore_process_user_tmpdir()
            .track_mux_wait()
            .retry_refusal(RefusalRetry {
                is_refusal: socket::refused_live_session,
                reruns: PREDISPATCH_REFUSAL_RERUNS,
                delay: PREDISPATCH_REFUSAL_DELAY,
            });
        if let Some(dir) = &self.runtime_dir {
            let dir = dir.to_string_lossy().into_owned();
            spec = spec
                .env("XDG_RUNTIME_DIR", dir.clone())
                .env("RIMZ_HOME", dir.clone())
                .env("XDG_STATE_HOME", dir.clone())
                .env("XDG_CONFIG_HOME", dir.clone())
                .env("XDG_CACHE_HOME", dir.clone())
                .env("HOME", dir.clone())
                .env("TMPDIR", dir)
                .env("SHELL", "/bin/sh")
                .env_remove("ENV");
        }
        #[cfg(test)]
        if let Some(dir) = &self.socket_dir {
            spec = spec.env("ZELLIJ_SOCKET_DIR", dir.to_string_lossy());
        }
        socket::normalize_socket_dir(&mut spec);
        spec
    }

    fn zellij_action(&self, session: &str) -> CommandSpec {
        self.cmd().args(["--session", session, "action"])
    }

    fn go_to_tab(&self, session: &str, index: u32) -> Result<()> {
        self.zellij_action(session)
            .args(["go-to-tab".to_owned(), index.to_string()])
            .run()
            .map(|_| ())
    }

    fn go_to_tab_position(&self, session: &str, tab_position: u64) -> Result<()> {
        let index = u32::try_from(tab_position.saturating_add(1)).unwrap_or(u32::MAX);
        self.go_to_tab(session, index)
    }

    fn go_to_lead_tab(&self, session: &str) -> Result<()> {
        if self.focused_terminal_client_ids(session).is_empty() {
            return Ok(());
        }
        self.go_to_tab(session, 1)
    }
}

#[cfg(test)]
pub(crate) mod tests;
