pub mod binaries;
mod capabilities;
mod command;
pub mod domain;
pub mod focus_anchor;
mod keymap;
mod mount_proof;
mod pane_writer;
mod popup;
mod reconcile;
pub(crate) mod recovery;
pub mod room_settings;
mod selection;
pub mod tab_name;
pub mod tmux;
pub(crate) mod typing;
pub(crate) mod width;
pub(crate) mod width_target;
pub mod winsize;
pub mod zellij;

pub(crate) use capabilities::{
    drops_desktop_osc, lists_full_cmdline, view_kind, wraps_osc_passthrough,
};
pub use command::CommandSpec;
use command::{COMMAND_TIMEOUT, LIST_SESSIONS_TIMEOUT};
#[cfg(test)]
pub(crate) use command::{FORBIDDEN_MUX_COMMAND_PREFIX, forbid_mux_commands_in};
pub(crate) use keymap::register_room_keys;
pub use pane_writer::{PaneWriter, exclude_pane_input};
use reconcile::{
    ReconcileAddErr, ReconcileAddOutcome, ReconcilePane, ViewSidebars, execute_close_plan,
    execute_reconcile_plan, group_reconcile_panes, plan_reconcile,
};
pub use reconcile::{
    ReconcileScope, SidebarLiveness, SidebarLivenessSource, SidebarRecovery, SidebarRepairFailure,
    SidebarViewRepair,
};
pub(crate) use selection::LiveSessions;
pub use selection::{auto_detect_backend, enclosing_mux, is_installed};
pub use tmux::TmuxBackend;
pub(crate) use width::{CLIENT_SIZE_ENV, WidthAdjust, client_size_from_env};
pub use width::{
    SidebarTarget, SidebarWidth, WidthPercent, WidthPermille, WidthStep, detect_terminal_size,
    split_along_longer_edge,
};
pub use zellij::ZellijBackend;

const COMPANION_STACK_MIN_CONTENT_ROWS: u64 = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
struct PaneRect {
    pane_id: PaneId,
    x: u64,
    y: u64,
    cols: u64,
    rows: u64,
}

const AMBIENT_MUX_ENV: [&str; 6] = [
    "TMUX",
    "TMUX_PANE",
    "ZELLIJ",
    "ZELLIJ_PANE_ID",
    "ZELLIJ_SESSION_NAME",
    "ZELLIJ_SESSION_ID",
];

pub const REMOTE_RECONNECT_ENV: &str = "RIMZ_REMOTE_RECONNECT";

pub const OUTER_SCROLL_BRACKET_ENV: &str = "RIMZ_OUTER_SCROLL_BRACKET";

pub const REMOTE_SUPERVISED_ENV: &str = "RIMZ_REMOTE_SUPERVISED";

pub const REMOTE_CLIENT_VERSION_ENV: &str = "RIMZ_REMOTE_CLIENT_VERSION";

pub const REMOTE_FORCE_VERSION_ENV: &str = "RIMZ_REMOTE_FORCE_VERSION";

pub(crate) const REMOTE_CLIENT_ENV: [&str; 7] = [
    REMOTE_CLIENT_VERSION_ENV,
    crate::proc::REMOTE_LINEAGE_ENV,
    REMOTE_RECONNECT_ENV,
    REMOTE_SUPERVISED_ENV,
    REMOTE_FORCE_VERSION_ENV,
    CLIENT_SIZE_ENV,
    OUTER_SCROLL_BRACKET_ENV,
];

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use crate::pane::ClientPaneView;
use crate::pane::keys::NamedKey;

use serde::{Deserialize, Serialize};

use crate::config::{MachineConfig, keys::RoomKeymap};
use crate::ids::{MuxName, PaneId, WorkspaceId};
use crate::pane::PaneRef;
use crate::utils::time::format_duration_bound;

const TAB_RENAME_TIMEOUT: Duration = Duration::from_secs(2);

pub const PRESENCE_STAMP_FRESH: Duration = Duration::from_secs(150);

#[derive(Debug, thiserror::Error)]
pub enum MuxErr {
    #[error(
        "connect to {mux} socket {} was denied: {reason}. A sandbox or permission profile may be blocking it; the room may be live. Run the command outside the sandbox, or ask to escalate.",
        socket.display()
    )]
    SocketConnectDenied {
        mux: MuxName,
        socket: PathBuf,
        reason: String,
    },
    #[error("could not acquire writer for pane {pane}: {source}")]
    PaneWriteLock {
        pane: PaneId,
        #[source]
        source: crate::disk::lock::LockErr,
    },
    #[error(
        "pane {pane} is not in room {session}; run `rimz pane list` to see its panes, or pass `--root <project>` to address another room"
    )]
    PaneNotInRoom { pane: PaneId, session: String },
    #[error("could not check that pane {pane} is in room {session}: {source}")]
    PaneRoomUnchecked {
        pane: PaneId,
        session: String,
        #[source]
        source: Box<MuxErr>,
    },
    #[error("multiplexer command `{program}` not found on PATH")]
    NotInstalled { program: String },
    #[error("no multiplexer found: install zellij or tmux")]
    NoMuxFound,
    #[error(
        "multiplexer command failed: {program} {}: {}",
        args_summary(args),
        stderr_summary(stderr)
    )]
    Command {
        program: String,
        args: String,
        stderr: String,
    },
    #[error("sidebar {pane} mounted in {view} but published no current-build heartbeat within 6 s")]
    SidebarMountUnproven { pane: String, view: String },
    #[error(
        "Zellij can't create this room's IPC socket: the path is {len} bytes and the AF_UNIX limit here is {limit}.\n    {}\nPoint Zellij at a shorter socket directory and re-run rimz:\n\n    export ZELLIJ_SOCKET_DIR=/tmp/zellij\n\nAdd the export to your shell profile to make it permanent. `rimz doctor` reports the socket headroom.",
        path.display()
    )]
    SocketPathTooLong {
        path: PathBuf,
        len: usize,
        limit: usize,
    },
    #[error(
        "Zellij reported that this room's IPC socket path is too long:\n    {}\nPoint Zellij at a shorter socket directory and re-run rimz:\n\n    export ZELLIJ_SOCKET_DIR=/tmp/zellij\n\nAdd the export to your shell profile to make it permanent. `rimz doctor` reports the socket headroom.",
        stderr_summary(stderr)
    )]
    SocketPathReportedTooLong { stderr: String },
    #[error("pane id `{pane_id}` belongs to `{actual}`, but `{expected}` backend was selected")]
    PaneBackendMismatch {
        pane_id: PaneId,
        expected: MuxName,
        actual: MuxName,
    },
    #[error(
        "Zellij presence plugin build ({running}) does not match this rimz build ({expected}); run `rimz reload`"
    )]
    PresenceBuildSkew { running: String, expected: String },
    #[error("could not parse mux output from `{program}`: {reason}")]
    Output { program: String, reason: String },
    #[error("session `{session}` is not active")]
    SessionNotFound { session: String },
    #[error(
        "this Zellij action has no session to address; run the command from a pane inside the room"
    )]
    NoSessionToAddress,
    #[error(
        "the RimZ tmux server cannot place panes: session `{session}` was asked for\n    {}\nbut its first pane opened in\n    {}\n\nThe server's own working directory has been deleted, and tmux skips a pane's\nrequested directory whenever it cannot read its own. Restart just the RimZ\nserver — this leaves any other tmux you are running untouched:\n\n    tmux -S {} kill-server\n",
        requested.display(),
        actual.display(),
        socket.display()
    )]
    ServerCwdUnusable {
        session: String,
        requested: PathBuf,
        actual: PathBuf,
        socket: PathBuf,
    },
    #[error(
        "multiplexer command `{program} {}` did not finish within {}; killed",
        args_summary(args),
        format_duration_bound(*timeout)
    )]
    Timeout {
        program: String,
        args: String,
        timeout: Duration,
    },
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, MuxErr>;

impl MuxErr {
    pub fn reason(&self) -> Option<&str> {
        let reason = match self {
            Self::Command { stderr, .. } => stderr,
            Self::Output { reason, .. } => reason,
            _ => return None,
        };
        Some(reason.trim()).filter(|reason| !reason.is_empty())
    }
}

fn args_summary(args: &str) -> String {
    let mut tokens = args.split_whitespace();
    let total = tokens.clone().count();
    let mut kept = Vec::new();
    let mut skip_value_for_flag = false;
    for token in &mut tokens {
        if skip_value_for_flag {
            skip_value_for_flag = false;
            continue;
        }
        if token.starts_with('-') {
            skip_value_for_flag = matches!(token, "--session" | "-S");
            continue;
        }
        kept.push(token);
        if kept.len() == 2 {
            break;
        }
    }
    if kept.is_empty() {
        kept.extend(args.split_whitespace().take(1));
    }
    if total > kept.len() {
        kept.push("...");
    }
    kept.join(" ")
}

fn stderr_summary(stderr: &str) -> String {
    let mut lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(5)
        .collect();
    let truncated_lines = lines.len() > 4;
    if truncated_lines {
        lines.truncate(4);
    }
    let mut summary = if lines.is_empty() {
        "no stderr".to_owned()
    } else {
        lines.join("\n")
    };
    if summary.len() > 400 {
        summary.truncate(summary.floor_char_boundary(400));
        summary.push_str("...");
    } else if truncated_lines {
        summary.push_str("\n...");
    }
    summary
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeymapBind {
    pub failed: Vec<String>,
}

impl KeymapBind {
    pub fn is_complete(&self) -> bool {
        self.failed.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaneCapture {
    pub pane_id: PaneId,
    pub raw_text: String,
    pub lines: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneReadConsistency {
    #[default]
    Cached,
    PreferAuthoritative,
    RequireAuthoritative,
}

#[derive(Clone, Debug, Default)]
pub struct PaneListOptions {
    pub session_name: Option<String>,
    pub runtime_paths: Option<crate::disk::paths::RuntimePaths>,
    pub workspace_id: Option<WorkspaceId>,
    pub min_topology_produced_at_ms: Option<u64>,
    pub consistency: PaneReadConsistency,
    pub command_timeout: Option<Duration>,
}

#[derive(Clone, Debug)]
pub struct PaneListing {
    pub authoritative: bool,
    pub panes: Vec<PaneRef>,
    pub views: Vec<(String, tab_name::ViewNaming)>,
    pub positions: Vec<(String, u32)>,
    pub observed_at_ms: u64,
    pub session_focus: Option<PaneId>,
    pub client_view: Option<ClientView>,
    pub client_sample_withheld: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneContentSize {
    pub rows: u16,
    pub cols: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewSize {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FittedPane {
    pub rows: u16,
    pub cols: Option<u16>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ViewFit {
    Fitted(std::collections::HashMap<PaneId, FittedPane>),
    Skipped,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaggingViews {
    pub target: ViewSize,
    pub views: Vec<crate::ids::ViewId>,
    pub reflow_lines: std::collections::HashMap<crate::ids::ViewId, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaggingView {
    pub view: crate::ids::ViewId,
    pub target: ViewSize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedPaneRoster {
    pub pane_ids: Vec<PaneId>,
    pub observed_at_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ClientFocusOptions {
    pub session_name: Option<String>,
    pub command_timeout: Option<Duration>,
}

#[derive(Clone, Debug, Default)]
pub struct ClientPresence {
    pub human_clients: usize,
    pub client_input_ms: BTreeMap<crate::ids::MuxClientId, u64>,
    pub unfocused_clients: BTreeSet<crate::ids::MuxClientId>,
    pub client_modes: BTreeMap<crate::ids::MuxClientId, crate::pane::RoomMode>,
    pub(crate) unrouted_clients: BTreeSet<crate::ids::MuxClientId>,
    pub(crate) unrouted_client_input_ms: BTreeMap<crate::ids::MuxClientId, u64>,
}

impl ClientPresence {
    pub(crate) fn last_input_ms(&self) -> Option<u64> {
        self.client_input_ms.values().copied().max()
    }
}

#[derive(Clone, Debug, Default)]
pub struct ClientView {
    pub clients: Vec<ClientPaneView>,
    pub viewed_panes: Vec<PaneId>,
    pub presence: ClientPresence,
}

impl ClientView {
    pub(crate) fn typing_clients(&self) -> Vec<ClientPaneView> {
        self.clients
            .iter()
            .filter(|client| {
                !typing::InputSource::uses_tty()
                    || !self.presence.unfocused_clients.contains(&client.client_id)
            })
            .cloned()
            .collect()
    }

    pub fn unique_live_focus(
        clients: &[ClientPaneView],
        viewed_panes: &[PaneId],
        live: &std::collections::HashSet<PaneId>,
    ) -> Option<PaneId> {
        if !clients.is_empty() {
            let live_viewed = clients
                .iter()
                .map(|client| &client.pane_id)
                .filter(|pane| live.contains(*pane))
                .collect::<std::collections::HashSet<_>>();
            if live_viewed.len() != 1
                || clients
                    .iter()
                    .any(|client| !live_viewed.contains(&client.pane_id))
            {
                return None;
            }
            return live_viewed.into_iter().next().cloned();
        }
        let live_viewed = viewed_panes
            .iter()
            .filter(|pane| live.contains(*pane))
            .collect::<std::collections::HashSet<_>>();
        if live_viewed.len() != 1 {
            return None;
        }
        live_viewed.into_iter().next().cloned()
    }
}

#[derive(Clone, Debug)]
pub struct SessionOptions {
    pub session_name: String,
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    pub extra_env: std::collections::BTreeMap<String, String>,
    pub birth_env_keys: &'static [&'static str],
    pub cwd: PathBuf,
    pub config: crate::config::MultiplexerConfig,
    pub detected_size: Option<(u16, u16)>,
    pub truecolor: bool,
}

pub(crate) fn pane_from_env_value(mux: MuxName, raw_env: &str) -> PaneId {
    match mux {
        MuxName::Zellij => raw_env
            .parse::<u64>()
            .map(crate::mux::zellij::pane_topology::ZellijPaneId::Terminal)
            .map(PaneId::from)
            .unwrap_or_else(|_| PaneId::from_parts(mux, format!("terminal_{raw_env}"))),
        MuxName::Tmux => PaneId::from_parts(mux, raw_env),
    }
}

pub const PANE_ENV_KEYS: [&str; 2] = ["ZELLIJ_PANE_ID", "TMUX_PANE"];

fn pane_env_key(mux: MuxName) -> &'static str {
    match mux {
        MuxName::Zellij => PANE_ENV_KEYS[0],
        MuxName::Tmux => PANE_ENV_KEYS[1],
    }
}

pub fn pane_env_pair(pane: &PaneId) -> Option<(&'static str, String)> {
    let value = match pane.mux() {
        MuxName::Zellij => crate::mux::zellij::pane_topology::ZellijPaneId::try_from(pane)
            .ok()?
            .terminal_id()?
            .to_string(),
        MuxName::Tmux => pane.raw().to_owned(),
    };
    Some((pane_env_key(pane.mux()), value))
}

fn pane_id_from_env(
    mux: MuxName,
    mut lookup: impl FnMut(&str) -> Option<String>,
) -> Option<PaneId> {
    let raw = lookup(pane_env_key(mux)).filter(|raw| !raw.is_empty())?;
    Some(pane_from_env_value(mux, &raw))
}

fn ambient_pane_id_from(mut lookup: impl FnMut(&str) -> Option<String>) -> Option<PaneId> {
    pane_id_from_env(MuxName::Zellij, &mut lookup)
        .or_else(|| pane_id_from_env(MuxName::Tmux, &mut lookup))
}

pub fn own_pane_id(mux: MuxName) -> Option<PaneId> {
    pane_id_from_env(mux, |key| crate::utils::env::var(key).ok())
}

pub fn ambient_pane_id() -> Option<PaneId> {
    ambient_pane_id_from(|key| crate::utils::env::var(key).ok())
}

#[derive(Clone, Debug)]
pub struct SidebarPaneOptions {
    pub runtime: crate::disk::paths::RuntimePaths,
    pub session_name: String,
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    pub extra_env: std::collections::BTreeMap<String, String>,
    pub cwd: PathBuf,
    pub target: SidebarTarget,
    pub max_percent: u16,
    pub detected_view_size: Option<(u16, u16)>,
    pub rimz_bin: PathBuf,
    pub pristine_birth: bool,
    pub config: crate::config::MultiplexerConfig,
    pub resume_tabs: Vec<ResumeTab>,
    pub refresh_ms: Option<u16>,
}

impl SidebarPaneOptions {
    pub(crate) fn for_recorded_room(
        runtime: &crate::disk::paths::RuntimePaths,
        workspace_id: &WorkspaceId,
        session_name: &str,
        project_root: &std::path::Path,
        cwd: &std::path::Path,
        machine: &MachineConfig,
        rimz_bin: PathBuf,
    ) -> Self {
        let width = SidebarWidth::from_config(&machine.theme);
        Self {
            runtime: runtime.clone(),
            session_name: session_name.to_owned(),
            workspace_id: workspace_id.clone(),
            project_root: project_root.to_path_buf(),
            extra_env: crate::agents::registry::room_env(runtime),
            cwd: cwd.to_path_buf(),
            target: width_target::resolve(runtime, width, None),
            max_percent: width.max_percent,
            detected_view_size: None,
            rimz_bin,
            pristine_birth: false,
            config: crate::config::MultiplexerConfig::from(machine),
            resume_tabs: Vec::new(),
            refresh_ms: None,
        }
    }
}

#[derive(Clone, Debug)]
struct WidthSyncOptions {
    pub session_name: String,
    pub workspace_id: WorkspaceId,
    pub target: SidebarTarget,
    pub max_percent: u16,
}

fn sidebar_serve_args(mux: MuxName, opts: &SidebarPaneOptions) -> Vec<String> {
    let mut args = vec![
        "sidebar".to_owned(),
        "serve".to_owned(),
        "--mux".to_owned(),
        mux.as_str().to_owned(),
        "--workspace-id".to_owned(),
        opts.workspace_id.as_str().to_owned(),
        "--session-name".to_owned(),
        opts.session_name.clone(),
    ];
    if let Some(refresh_ms) = opts.refresh_ms {
        args.extend(["--refresh-ms".to_owned(), refresh_ms.to_string()]);
    }
    args
}

fn sidebar_serve_argv(mux: MuxName, opts: &SidebarPaneOptions) -> Vec<String> {
    let mut argv = vec![opts.rimz_bin.to_string_lossy().into_owned()];
    argv.extend(sidebar_serve_args(mux, opts));
    argv
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeTab {
    pub label: String,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub layout: LayoutPanes,
}

impl ResumeTab {
    pub fn pane_count(&self) -> usize {
        self.layout
            .columns
            .iter()
            .map(|column| column.panes.len())
            .sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ResumeTabUnconfirmed {
    #[error("no tab of that name is open")]
    Absent,
    #[error("its tab holds {found} of {planned} panes")]
    ShortOfPanes { found: usize, planned: usize },
    #[error("{opened} of {planned} tabs of that name opened whole")]
    IncompleteNamesakes { opened: usize, planned: usize },
    #[error("the session's tabs could not be listed: {0}")]
    Unlisted(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResumeTabShape {
    name: String,
    panes: usize,
}

fn confirm_resume_tab_shapes(
    planned: &[ResumeTabShape],
    live: &[ResumeTabShape],
) -> Vec<std::result::Result<(), ResumeTabUnconfirmed>> {
    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, tab) in planned.iter().enumerate() {
        groups.entry(tab.name.as_str()).or_default().push(index);
    }
    let mut live_by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for view in live {
        live_by_name
            .entry(view.name.as_str())
            .or_default()
            .push(view.panes);
    }
    let mut outcomes = vec![Ok(()); planned.len()];
    for (name, indices) in groups {
        let live_panes = live_by_name.remove(name).unwrap_or_default();
        if let [index] = indices.as_slice() {
            let needed = planned[*index].panes;
            if !live_panes.iter().any(|&panes| panes >= needed) {
                outcomes[*index] = Err(match live_panes.into_iter().max() {
                    Some(found) => ResumeTabUnconfirmed::ShortOfPanes {
                        found,
                        planned: needed,
                    },
                    None => ResumeTabUnconfirmed::Absent,
                });
            }
            continue;
        }
        let needed = planned[indices[0]].panes;
        let opened = live_panes.iter().filter(|&&panes| panes >= needed).count();
        if opened < indices.len() {
            let error = ResumeTabUnconfirmed::IncompleteNamesakes {
                opened,
                planned: indices.len(),
            };
            for index in indices {
                outcomes[index] = Err(error.clone());
            }
        }
    }
    outcomes
}

#[derive(Clone, Debug, Default)]
pub struct PopupRequest {
    pub session_name: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub client: Option<String>,
    pub anchor_pane: Option<PaneId>,
    pub runtime_paths: Option<crate::disk::paths::RuntimePaths>,
    pub size: crate::config::PopupConfig,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PopupOutcome {
    Opened,
    Revealed(PaneId),
}

#[derive(Clone, Debug, Default)]
pub struct SplitPaneOptions {
    pub target: SplitTarget,
    pub cwd: Option<String>,
    pub command: Option<Vec<String>>,
    pub title: Option<crate::pane::PaneTitle>,
    pub close_on_exit: bool,
    pub env: BTreeMap<String, String>,
    pub placement: SplitPlacement,
    pub focus: bool,
}

impl SplitPaneOptions {
    pub(crate) fn from_command(pane: &PaneCmd, cwd: &std::path::Path) -> Self {
        Self {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            command: Some(pane.argv.clone()),
            title: pane.name.clone(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompanionPaneAppend {
    Opened,
    Full,
}

#[derive(Debug, thiserror::Error)]
pub enum CompanionAppendErr {
    #[error(transparent)]
    BeforeSpawn(MuxErr),
    #[error(transparent)]
    Spawn(MuxErr),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SplitTarget {
    #[default]
    Ambient,
    Pane(PaneId),
    Session(String),
    SessionPane {
        session_name: String,
        pane_id: PaneId,
    },
}

impl SplitTarget {
    fn session_name(&self) -> Option<&str> {
        match self {
            Self::Session(session_name) | Self::SessionPane { session_name, .. } => {
                Some(session_name)
            }
            Self::Ambient | Self::Pane(_) => None,
        }
    }

    fn pane_id(&self) -> Option<&PaneId> {
        match self {
            Self::Pane(pane_id) | Self::SessionPane { pane_id, .. } => Some(pane_id),
            Self::Ambient | Self::Session(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitPlacement {
    Directional(SplitDirection),
    Rejoin(SplitDirection),
    Stacked,
}

impl Default for SplitPlacement {
    fn default() -> Self {
        Self::Directional(SplitDirection::default())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SplitDirection {
    Left,
    #[default]
    Right,
    Down,
}

#[derive(Clone, Debug)]
pub struct PresencePluginOptions {
    pub session_name: String,
    pub workspace_id: WorkspaceId,
    pub wasm: PathBuf,
    pub rimz_bin: PathBuf,
    pub keymap: RoomKeymap,
    pub project_root: PathBuf,
    pub session_options: Vec<zellij::ZellijSessionOption>,
}

impl PresencePluginOptions {
    pub(crate) fn from_config(
        session_name: &str,
        workspace_id: &WorkspaceId,
        wasm: PathBuf,
        rimz_bin: PathBuf,
        config: &MachineConfig,
        project_root: &std::path::Path,
    ) -> Self {
        Self {
            session_name: session_name.to_owned(),
            workspace_id: workspace_id.clone(),
            wasm,
            rimz_bin,
            keymap: config.room_keymap(),
            project_root: project_root.to_owned(),
            session_options: zellij::zellij_session_options(&config.zellij),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPane {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneCmd {
    pub argv: Vec<String>,
    pub name: Option<crate::pane::PaneTitle>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutColumn {
    pub panes: Vec<PaneCmd>,
    pub stacked: bool,
}

impl LayoutColumn {
    fn split_leading(&self, program: &str) -> Result<(&PaneCmd, &[PaneCmd])> {
        self.panes.split_first().ok_or_else(|| MuxErr::Output {
            program: program.to_owned(),
            reason: "tab layout has an empty column".to_owned(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutPanes {
    pub columns: Vec<LayoutColumn>,
    pub focused_pane: usize,
}

impl LayoutPanes {
    fn leading_pane(&self, program: &str) -> Result<&PaneCmd> {
        let (column, _) = self.columns.split_first().ok_or_else(|| MuxErr::Output {
            program: program.to_owned(),
            reason: "tab layout has no columns".to_owned(),
        })?;
        column.split_leading(program).map(|(pane, _)| pane)
    }

    fn focus_position(&self) -> usize {
        let pane_count = self.columns.iter().map(|column| column.panes.len()).sum();
        if self.focused_pane < pane_count {
            self.focused_pane
        } else {
            0
        }
    }
}

#[derive(Clone, Debug)]
pub struct TabOptions {
    pub env: BTreeMap<String, String>,
    pub title: String,
    pub panes: LayoutPanes,
    pub focus: bool,
    pub after: Option<PaneId>,
    pub sidebar: SidebarPaneOptions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonView {
    pub name: String,
    pub panes: Vec<HostPane>,
    pub lead: bool,
}

#[derive(Clone, Debug)]
pub struct BackgroundViewOptions {
    pub view: DaemonView,
    pub sidebar: SidebarPaneOptions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundViewLaunch {
    AlreadyRunning,
    Launched,
    Deferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewShown {
    Shown,
    Absent,
    NoClient,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionHealth {
    Healthy,
    Reborn,
    Stuck,
    Unresponsive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionLiveness {
    Live,
    Exited,
    Absent,
}

pub trait MuxBackend: Send + Sync {
    fn open_popup(&self, _request: &PopupRequest) -> Result<PopupOutcome> {
        Err(MuxErr::Output {
            program: self.name().to_string(),
            reason: "popups are not supported".to_owned(),
        })
    }

    fn close_pane_on_exit(&self, _pane: &PaneId) -> Result<()> {
        Ok(())
    }

    fn lagging_views(&self, _session: &str) -> Result<Option<LaggingViews>> {
        Ok(None)
    }

    fn lagging_view(&self, _session: &str, _pane: &PaneId) -> Result<Option<LaggingView>> {
        Ok(None)
    }

    fn fit_views(
        &self,
        views: &[crate::ids::ViewId],
        _target: ViewSize,
        _sidebar_cols: std::num::NonZeroU16,
    ) -> Result<Vec<ViewFit>> {
        Ok(views.iter().map(|_| ViewFit::Skipped).collect())
    }

    fn name(&self) -> MuxName;
    fn ensure_session(&self, _opts: &SessionOptions) -> Result<()> {
        Ok(())
    }
    fn attach_command(&self, name: &str, config: &crate::config::MultiplexerConfig) -> CommandSpec;
    fn attach_may_drop_early(&self) -> bool {
        false
    }
    fn attach_existing_command(&self, name: &str) -> CommandSpec;
    fn attach_readonly_command(&self, name: &str) -> CommandSpec;
    fn detach(&self, name: &str) -> Result<()>;
    fn kill_session(&self, name: &str) -> Result<()>;
    fn list_sessions(&self) -> Result<Vec<String>> {
        self.list_sessions_within(LIST_SESSIONS_TIMEOUT)
    }
    fn list_sessions_within(&self, timeout: Duration) -> Result<Vec<String>>;
    fn session_liveness(&self, name: &str) -> Result<SessionLiveness> {
        let sessions = self.list_sessions_within(LIST_SESSIONS_TIMEOUT)?;
        Ok(if sessions.iter().any(|session| session == name) {
            SessionLiveness::Live
        } else {
            SessionLiveness::Absent
        })
    }
    fn server_socket_name(&self, name: &str) -> Option<String> {
        let _ = name;
        None
    }
    fn cached_pane_roster(
        &self,
        session: &str,
        workspace_id: &WorkspaceId,
    ) -> Option<CachedPaneRoster> {
        let _ = (session, workspace_id);
        None
    }

    fn cached_client_view(
        &self,
        runtime: &crate::disk::paths::RuntimePaths,
        session: &str,
    ) -> Option<(u64, ClientView)> {
        let _ = (runtime, session);
        None
    }
    fn list_panes(&self, opts: PaneListOptions) -> Result<PaneListing>;
    fn pane_content_size(
        &self,
        pane: &PaneId,
        session: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<PaneContentSize>>;
    fn client_view(&self, opts: ClientFocusOptions) -> Result<ClientView> {
        let _ = opts;
        Ok(ClientView::default())
    }
    fn split_pane(&self, opts: SplitPaneOptions) -> Result<Option<PaneId>>;

    fn append_companion_pane(
        &self,
        opts: SplitPaneOptions,
    ) -> std::result::Result<CompanionPaneAppend, CompanionAppendErr>;
    fn focus_pane(&self, pane: &PaneId, session: Option<&str>) -> Result<()>;
    fn focus_pane_from(
        &self,
        pane: &PaneId,
        _source: &PaneId,
        session: &str,
        _runtime: &crate::disk::paths::RuntimePaths,
    ) -> Result<()> {
        self.focus_pane(pane, Some(session))
    }
    fn toggle_fullscreen(&self, pane: &PaneId, session: Option<&str>) -> Result<()>;
    fn nudge_sidebar_width(
        &self,
        session: &str,
        pane: &PaneId,
        current_cols: u16,
        target_cols: u16,
    ) -> Result<()>;
    fn record_sidebar_width_default(&self, _session: &str, _cols: u16) -> Result<()> {
        Ok(())
    }
    fn apply_room_keymap(
        &self,
        _keymap: &crate::config::keys::RoomKeymap,
        _rimz_bin: &std::path::Path,
    ) -> Result<KeymapBind> {
        Ok(KeymapBind::default())
    }
    fn require_pane_in_session(&self, pane: &PaneId, session: &str) -> Result<()> {
        let held = self
            .list_panes(PaneListOptions {
                session_name: Some(session.to_owned()),
                consistency: PaneReadConsistency::RequireAuthoritative,
                ..Default::default()
            })
            .map(|listing| listing.panes.into_iter().map(|listed| listed.pane_id));
        require_held_pane(pane, session, held)
    }
    fn capture_pane(
        &self,
        pane: &PaneId,
        session: &str,
        lines: Option<u16>,
        ansi: bool,
    ) -> Result<PaneCapture>;
    fn send_keys(&self, pane: &PaneId, session: &str, text: &str) -> Result<()>;
    fn send_key(&self, pane: &PaneId, session: &str, key: NamedKey) -> Result<()>;
    fn paste_text(&self, pane: &PaneId, session: &str, text: &str) -> Result<()>;
    fn open_sidebar(
        &self,
        opts: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> Result<()>;
    fn probe_session_health(&self, name: &str) -> Result<SessionHealth> {
        let _ = name;
        Ok(SessionHealth::Healthy)
    }
    fn session_accepts_agent_close(&self, name: &str) -> bool {
        self.list_sessions()
            .map(|sessions| sessions.iter().any(|session| session == name))
            .unwrap_or(false)
    }
    fn ensure_clean_session(
        &self,
        opts: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> Result<SessionHealth> {
        let _ = (opts, background_views);
        Ok(SessionHealth::Healthy)
    }
    fn purge_resurrection_cache(&self, name: &str) -> Vec<PathBuf> {
        let _ = name;
        Vec::new()
    }
    fn resurrection_cache_paths(&self, name: &str) -> Option<(PathBuf, Vec<PathBuf>)> {
        let _ = name;
        None
    }
    fn reconcile_sidebars(
        &self,
        opts: &SidebarPaneOptions,
        live: &dyn SidebarLivenessSource,
        scope: ReconcileScope,
    ) -> Result<SidebarRecovery>;
    fn close_duplicate_sidebars(
        &self,
        session_name: &str,
        workspace_id: &WorkspaceId,
        live: &dyn SidebarLivenessSource,
    ) -> Result<SidebarRecovery>;
    fn open_background_view(&self, opts: &BackgroundViewOptions) -> Result<BackgroundViewLaunch>;
    fn open_tab(&self, opts: &TabOptions) -> Result<()>;
    fn show_view(&self, session: &str, name: &str) -> Result<ViewShown>;

    fn confirm_resume_tabs(
        &self,
        session: &str,
        tabs: &[ResumeTab],
    ) -> Vec<std::result::Result<(), ResumeTabUnconfirmed>>;

    fn rename_tab(
        &self,
        session: &str,
        anchor: &PaneId,
        name: &str,
        intent: tab_name::TabNameIntent,
    ) -> Result<()>;
    fn close_pane(&self, session: &str, pane: &PaneId) -> Result<()>;
    fn close_tab_of_pane(&self, session: &str, pane: &PaneId) -> Result<()>;
    fn close_view_floating_panes(&self, session: &str, anchor: &PaneId) -> Result<Vec<PaneId>> {
        let _ = (session, anchor);
        Ok(Vec::new())
    }
    fn clear_way_for_split(&self, session: &str, pane: &PaneId) -> Result<()> {
        let _ = (session, pane);
        Ok(())
    }
    fn reveal_pane(&self, session: &str, pane: &PaneId) -> Result<()> {
        let _ = (session, pane);
        Ok(())
    }
    fn ensure_presence_plugin(&self, _opts: &PresencePluginOptions) -> Result<()> {
        Ok(())
    }
    fn version(&self) -> Result<String>;
}

pub fn backend_for(mux: MuxName) -> Box<dyn MuxBackend> {
    match mux {
        MuxName::Zellij => Box::new(ZellijBackend::default()),
        MuxName::Tmux => Box::new(TmuxBackend::default()),
    }
}

pub(super) fn memoized_version(cache: &OnceLock<String>, spec: &CommandSpec) -> Result<String> {
    memoized_version_with_timeout(cache, spec, COMMAND_TIMEOUT)
}

fn memoized_version_with_timeout(
    cache: &OnceLock<String>,
    spec: &CommandSpec,
    timeout: Duration,
) -> Result<String> {
    if let Some(cached) = cache.get() {
        return Ok(cached.clone());
    }
    let output = spec.output_raw_with_timeout(timeout)?;
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(cache.get_or_init(|| raw).clone())
}

fn ensure_pane_backend(pane: &PaneId, expected: MuxName) -> Result<()> {
    let actual = pane.mux();
    if actual != expected {
        return Err(MuxErr::PaneBackendMismatch {
            pane_id: pane.clone(),
            expected,
            actual,
        });
    }
    Ok(())
}

fn require_held_pane(
    pane: &PaneId,
    session: &str,
    held: Result<impl IntoIterator<Item = PaneId>>,
) -> Result<()> {
    let held = held.map_err(|source| MuxErr::PaneRoomUnchecked {
        pane: pane.clone(),
        session: session.to_owned(),
        source: Box::new(source),
    })?;
    if held.into_iter().any(|held_pane| held_pane == *pane) {
        return Ok(());
    }
    Err(MuxErr::PaneNotInRoom {
        pane: pane.clone(),
        session: session.to_owned(),
    })
}

fn capture_tail(raw_text: String, max_lines: Option<u16>) -> (String, Vec<String>) {
    let mut lines: Vec<String> = raw_text.lines().map(str::to_owned).collect();
    let Some(max_lines) = max_lines else {
        return (raw_text, lines);
    };
    while lines
        .last()
        .is_some_and(|line| anstream::adapter::strip_str(line).all(|text| text.trim().is_empty()))
    {
        lines.pop();
    }
    lines.drain(..lines.len().saturating_sub(usize::from(max_lines)));
    let mut trimmed = lines.join("\n");
    if raw_text.ends_with('\n') && !trimmed.is_empty() {
        trimmed.push('\n');
    }
    (trimmed, lines)
}

pub(crate) fn live_session_shares_pid_namespace(
    backend: &dyn MuxBackend,
    session_name: &str,
    workspace_id: &crate::ids::WorkspaceId,
) -> bool {
    if !cfg!(target_os = "linux") {
        return true;
    }
    if crate::config::Isolation::process_in_mount_view()
        || crate::proc::pid_namespace_id().is_none()
    {
        return false;
    }
    let self_pid = std::process::id();
    let pane_pids: Vec<u32> = backend
        .list_panes(PaneListOptions {
            session_name: Some(session_name.to_owned()),
            workspace_id: Some(workspace_id.clone()),
            consistency: PaneReadConsistency::PreferAuthoritative,
            ..Default::default()
        })
        .map(|listing| listing.panes)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pane| pane.pane_pid)
        .filter(|&pid| pid > 1 && pid != self_pid)
        .collect();
    let server_socket_name = backend.server_socket_name(session_name);
    live_session_shares_pid_namespace_for_panes(
        &pane_pids,
        session_name,
        server_socket_name.as_deref(),
        workspace_id,
    )
}

fn live_session_shares_pid_namespace_for_panes(
    pane_pids: &[u32],
    session_name: &str,
    server_socket_name: Option<&str>,
    workspace_id: &crate::ids::WorkspaceId,
) -> bool {
    let procs = if pane_pids.is_empty() && cfg!(target_os = "linux") {
        crate::proc::list_processes()
    } else {
        Vec::new()
    };
    live_session_shares_pid_namespace_with(
        cfg!(target_os = "linux"),
        crate::config::Isolation::process_in_mount_view(),
        crate::proc::pid_namespace_id(),
        pane_pids,
        &procs,
        session_name,
        server_socket_name,
        workspace_id,
        crate::proc::own_uid(),
        crate::proc::pid_shares_current_namespace,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure namespace-proof core with injected system probes for unit testing"
)]
fn live_session_shares_pid_namespace_with(
    linux: bool,
    in_mount_view: bool,
    current_ns: Option<&str>,
    pane_pids: &[u32],
    procs: &[crate::proc::ProcInfo],
    session_name: &str,
    server_socket_name: Option<&str>,
    workspace_id: &crate::ids::WorkspaceId,
    own_uid: Option<u32>,
    pid_in_current_ns: impl Fn(u32) -> bool,
) -> bool {
    if !linux {
        return true;
    }
    if in_mount_view || current_ns.is_none() {
        return false;
    }
    if !pane_pids.is_empty() {
        return pane_pids.iter().any(|&pid| pid_in_current_ns(pid));
    }
    if zellij::zellij_server_pid(procs, session_name, server_socket_name, own_uid)
        .is_some_and(&pid_in_current_ns)
    {
        return true;
    }
    let Some(own_uid) = own_uid else {
        return false;
    };
    let ws = workspace_id.as_str();
    procs.iter().any(|proc| {
        proc.real_uid == own_uid
            && is_sidebar_process_for_room(&proc.cmdline, ws, session_name)
            && pid_in_current_ns(proc.pid)
    })
}

fn is_sidebar_process_for_room(cmdline: &str, ws: &str, session_name: &str) -> bool {
    let mut words = cmdline.split_whitespace().peekable();
    let mut sidebar_command = false;
    let mut has_workspace = false;
    let mut has_session = false;
    while let Some(word) = words.next() {
        sidebar_command |=
            word == "sidebar" && matches!(words.peek().copied(), Some("serve" | "host"));
        has_workspace |= matches!(word, "--workspace-id" | "--workspace")
            && words.peek().copied() == Some(ws)
            || word.strip_prefix("--workspace-id=") == Some(ws)
            || word.strip_prefix("--workspace=") == Some(ws);
        has_session |= matches!(word, "--session-name" | "--session")
            && words.peek().copied() == Some(session_name)
            || word.strip_prefix("--session-name=") == Some(session_name)
            || word.strip_prefix("--session=") == Some(session_name);
    }
    sidebar_command && has_workspace && has_session
}

#[cfg(test)]
mod tests;
