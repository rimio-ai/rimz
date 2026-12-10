//! Multiplexer abstraction.
//!
//! Everything correctness-critical (store, hooks, schemas) sits
//! above this trait and is identical across backends. Raw pane IDs live
//! only inside the adapter — see [`crate::ids::PaneId`] for the normalized
//! form that travels everywhere else. [`PaneWriter`] serializes complete input batches.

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
pub mod recovery;
pub mod room_settings;
mod selection;
pub mod tab_name;
pub mod tmux;
pub(crate) mod typing;
pub(crate) mod width;
pub(crate) mod width_target;
pub mod winsize;
pub mod zellij;

pub use capabilities::drops_desktop_osc;
pub(crate) use capabilities::{lists_full_cmdline, view_kind, wraps_osc_passthrough};
pub use command::CommandSpec;
pub(crate) use command::{COMMAND_TIMEOUT, LIST_SESSIONS_TIMEOUT};
#[cfg(test)]
pub(crate) use command::{FORBIDDEN_MUX_COMMAND_PREFIX, forbid_mux_commands_in};
pub(crate) use keymap::register_room_keys;
pub use pane_writer::{PaneWriter, exclude_pane_input};
use reconcile::{
    ReconcileAddErr, ReconcileAddOutcome, ReconcilePane, ReconcilePaneRole, ViewSidebars,
    execute_close_plan, execute_reconcile_plan, group_reconcile_panes, plan_reconcile,
};
pub use reconcile::{
    ReconcileScope, SidebarLiveness, SidebarLivenessSource, SidebarRecovery, SidebarRepairFailure,
    SidebarViewRepair,
};
pub(crate) use selection::LiveSessions;
pub use selection::{auto_detect_backend, enclosing_mux, is_installed};
pub use tmux::TmuxBackend;
pub use width::{
    CLIENT_SIZE_ENV, SidebarTarget, SidebarWidth, WidthAdjust, WidthPercent, WidthPermille,
    WidthStep, client_size_from_env, detect_terminal_size, split_along_longer_edge,
};
pub use zellij::ZellijBackend;

const COMPANION_STACK_MIN_CONTENT_ROWS: u64 = 10;

/// Outer pane rectangle, including backend-owned frame cells where applicable.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PaneRect {
    pane_id: PaneId,
    x: u64,
    y: u64,
    cols: u64,
    rows: u64,
}

/// Ambient pane and session identity, not multiplexer endpoint configuration.
pub(crate) const AMBIENT_MUX_ENV: [&str; 6] = [
    "TMUX",
    "TMUX_PANE",
    "ZELLIJ",
    "ZELLIJ_PANE_ID",
    "ZELLIJ_SESSION_NAME",
    "ZELLIJ_SESSION_ID",
];

/// Marks an SSH attach started by the local reconnect supervisor's retry
/// loop, so the remote room start uses its reconnect posture.
pub const REMOTE_RECONNECT_ENV: &str = "RIMZ_REMOTE_RECONNECT";

/// Marks a remote room launch whose SSH parent already owns the terminal's
/// alternate-scroll bracket.
pub const OUTER_SCROLL_BRACKET_ENV: &str = "RIMZ_OUTER_SCROLL_BRACKET";

/// Marks a remote attach whose local supervisor relays stdout and interprets
/// reconnect exit sentinels. The host writes the room-open sentinel before
/// launching its multiplexer client.
pub const REMOTE_SUPERVISED_ENV: &str = "RIMZ_REMOTE_SUPERVISED";

/// Local client version carried to the remote RimZ for launch-time skew
/// notices.
pub const REMOTE_CLIENT_VERSION_ENV: &str = "RIMZ_REMOTE_CLIENT_VERSION";

/// Marks a remote attach that may proceed across a minor version mismatch.
pub const REMOTE_FORCE_VERSION_ENV: &str = "RIMZ_REMOTE_FORCE_VERSION";

/// Remote launch context removed at server birth, not from attach clients
/// whose lineage is needed for predecessor reaping.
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

/// Best-effort tab chrome must never inherit the full structural-command wait.
/// Healthy local renames complete in milliseconds; a stuck backend may drop a
/// glyph update rather than retain a worker for the general 30s bound.
pub(crate) const TAB_RENAME_TIMEOUT: Duration = Duration::from_secs(2);

/// How young the presence stamp must be for the producer to trust the push
/// channel and use `EVENT_PANE_TTL`. 2.5× the plugin's 60s keepalive — two
/// missed keepalives of slack, the same ratio the sidebar heartbeat TTL keeps
/// over its write cadence. Past this the channel reads as dead and the
/// producer reverts to `SNAPSHOT_CACHE_TTL` poll mode, byte-identical to a
/// session with no push channel. tmux's control-mode watch writes the stamp
/// while attached and lapses back to poll mode after true silence.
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
        "[mux] default selects {mux}, which isn't installed. Install {mux}, or change [mux] default in your RimZ config (`rimz config`)."
    )]
    ConfiguredMuxNotInstalled { mux: MuxName },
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
    /// A repair's new sidebar pane mounted, but its process published no
    /// current-build heartbeat before the mount-proof deadline.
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
        summary.truncate(last_char_boundary_at_or_before(&summary, 400));
        summary.push_str("...");
    } else if truncated_lines {
        summary.push_str("\n...");
    }
    summary
}

fn last_char_boundary_at_or_before(value: &str, max: usize) -> usize {
    if value.len() <= max {
        return value.len();
    }
    value
        .char_indices()
        .map(|(idx, _)| idx)
        .take_while(|idx| *idx <= max)
        .last()
        .unwrap_or(0)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaneCapture {
    pub pane_id: PaneId,
    pub raw_text: String,
    pub lines: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneReadConsistency {
    /// Use a valid pushed topology, requesting a newer push when needed.
    #[default]
    Cached,
    /// Query mux truth first, then fall back to a valid pushed topology.
    PreferAuthoritative,
    /// Query mux truth and propagate failure. Only this state licenses
    /// destructive decisions from pane absence.
    RequireAuthoritative,
}

#[derive(Clone, Debug, Default)]
pub struct PaneListOptions {
    pub session_name: Option<String>,
    /// Exact runtime paths to consult for backend-specific latency hints.
    /// Backends that do not have such a hint ignore it. When absent, backends
    /// resolve paths from `workspace_id`.
    pub runtime_paths: Option<crate::disk::paths::RuntimePaths>,
    /// Workspace identity used when `runtime_paths` is absent or when the
    /// backend must ask a room-owned helper to refresh a hint.
    pub workspace_id: Option<WorkspaceId>,
    /// Minimum acceptable `produced_at_ms` for backend-specific topology
    /// caches. Backends without such a cache ignore it.
    pub min_topology_produced_at_ms: Option<u64>,
    /// Read safety policy. Only `RequireAuthoritative` licenses destructive
    /// absence decisions. Backends whose primary listing is authoritative
    /// ignore this distinction.
    pub consistency: PaneReadConsistency,
    /// Override the backend's default subprocess timeout. `None` uses the
    /// backend's default (30s). Set to a shorter value for latency-sensitive
    /// probes (e.g. the self-close watchdog) where a hung Zellij should not
    /// block the caller for the full timeout.
    pub command_timeout: Option<Duration>,
}

#[derive(Clone, Debug)]
pub struct PaneListing {
    /// Whether `panes` is the mux server's own answer, complete for each tab it
    /// lists, rather than a cached projection. Whole tabs may still be omitted.
    pub authoritative: bool,
    pub panes: Vec<PaneRef>,
    /// Naming metadata keyed by the same view ids carried by `panes`.
    pub views: Vec<(String, tab_name::ViewNaming)>,
    /// Native tab indices keyed by the same view ids carried by `panes`.
    pub positions: Vec<(String, u32)>,
    /// Wall-clock millisecond when the pane source observed this topology.
    /// For a topology-cache hit this is the cache's `produced_at_ms`; other
    /// backends stamp it before the live mux read starts.
    pub observed_at_ms: u64,
    /// Session focus resolved by a backend push source that already owns the full
    /// session topology. Used only when the named pane survives listing filters.
    pub session_focus: Option<PaneId>,
    /// Client focus/presence carried by the same source as `panes`. `None`
    /// means the caller must sample the backend directly if it needs it.
    pub client_view: Option<ClientView>,
    /// The source withheld unsettled clients; direct samples need roster fencing.
    pub client_sample_withheld: bool,
}

/// The pane's drawable terminal rectangle, excluding backend chrome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneContentSize {
    pub rows: u16,
    pub cols: u16,
}

/// Client-sized rectangle to apply to a hidden view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewSize {
    pub cols: u16,
    pub rows: u16,
}

/// Laid-out rows and, only when explicitly reasserted, sidebar columns from a fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FittedPane {
    pub rows: u16,
    pub cols: Option<u16>,
}

/// One view's outcome in an ordered hidden-view fit.
#[derive(Debug, PartialEq, Eq)]
pub enum ViewFit {
    Fitted(std::collections::HashMap<PaneId, FittedPane>),
    Skipped,
    Failed,
}

/// Hidden views that lag the attached session's current view, most recent first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaggingViews {
    pub target: ViewSize,
    pub views: Vec<crate::ids::ViewId>,
    /// Normal-screen history lines, keyed by the lagging view.
    pub reflow_lines: std::collections::HashMap<crate::ids::ViewId, u64>,
}

/// A jump destination that needs fitting before it is revealed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaggingView {
    pub view: crate::ids::ViewId,
    pub target: ViewSize,
}

/// The freshest pane roster a backend push channel has cached without a
/// control-plane command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedPaneRoster {
    pub pane_ids: Vec<PaneId>,
    pub observed_at_ms: u64,
}

#[derive(Clone, Debug, Default)]
pub struct ClientFocusOptions {
    pub session_name: Option<String>,
    /// Override the backend's default subprocess timeout. The hook ingestion
    /// path uses a short bound because this is a best-effort pane recovery
    /// probe, never a precondition for recording the lifecycle event.
    pub command_timeout: Option<Duration>,
}

#[derive(Clone, Debug, Default)]
pub struct ClientPresence {
    pub human_clients: usize,
    /// Last input in Unix milliseconds, omitting clients without a known clock.
    pub client_input_ms: BTreeMap<crate::ids::MuxClientId, u64>,
    /// Clients whose outer terminal is known to lack focus; empty when unreported.
    pub unfocused_clients: BTreeSet<crate::ids::MuxClientId>,
    /// Non-normal modes, kept separate from pane-view identity.
    pub client_modes: BTreeMap<crate::ids::MuxClientId, crate::pane::RoomMode>,
    /// Clients that draw pane output but route no view: tmux's `ignore-size`
    /// clients without `no-output` (the read-only share). No presence figure
    /// counts them; only the renderer's client attach count reads them.
    pub(crate) unrouted_clients: BTreeSet<crate::ids::MuxClientId>,
}

impl ClientPresence {
    pub fn last_input_ms(&self) -> Option<u64> {
        self.client_input_ms.values().copied().max()
    }
}

/// The routing sample of who views which pane, not the list of clients that receive pane output:
/// tmux leaves every `ignore-size` client out of `clients` and the presence figures. The read-only
/// share draws output and is listed only in `ClientPresence::unrouted_clients`; the room's control
/// client draws nothing and is listed nowhere. A rule about who receives what a pane writes reads
/// both sets.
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

    /// Resolve fresh attached-client evidence only when every observation names
    /// the same live pane. Detailed client rows outrank summarized pane ids;
    /// dead summarized panes do not invalidate one distinct live pane.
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
    /// The room's identity, stamped into the session environment at birth
    /// ([`crate::workspace::pin_env`]) so every pane — and so every agent and
    /// its in-pane hook children — inherits the workspace it lives in. A
    /// daemon-routed hook child inherits its daemon's env instead; resolution
    /// recovers the pin from the in-pane agent process
    /// ([`crate::workspace::WorkspaceResolver::resolve_daemon_participant_with_pin_recovery`]).
    pub workspace_id: WorkspaceId,
    pub project_root: PathBuf,
    /// Adapter-owned enrichment environment carried through the room session seam.
    pub extra_env: std::collections::BTreeMap<String, String>,
    /// Keys of `extra_env` a live session keeps once it holds them: a later start
    /// or attach from another shell leaves their birth value in place. Zellij
    /// stamps the environment only at server birth, so only tmux reads this.
    pub birth_env_keys: &'static [&'static str],
    pub cwd: PathBuf,
    pub config: crate::config::MultiplexerConfig,
    /// The birth's terminal `(cols, rows)`, detected locally
    /// ([`detect_terminal_size`]) or shipped by a connecting SSH client. tmux
    /// sizes a detached birth with `-x`/`-y` so a fixed sidebar width is
    /// correct before the client attaches; `None` leaves the backend's default
    /// geometry. Zellij ignores it (a background session adopts the client
    /// size on attach).
    pub detected_size: Option<(u16, u16)>,
    /// The launching terminal advertises 24-bit color ([`crate::tui::truecolor`]).
    /// When true, the tmux birth stamps `COLORTERM=truecolor` into the session
    /// environment so panes inside the room detect truecolor despite tmux's
    /// `tmux-256color`/empty-`COLORTERM` default. Zellij ignores it: its panes
    /// inherit the attaching client's env.
    pub truecolor: bool,
}

/// Normalize a raw per-pane mux env value into a [`PaneId`]: Zellij exposes a
/// bare integer in `ZELLIJ_PANE_ID` (normalized as `terminal_<id>`), tmux the
/// full raw id (`%<n>`) in `TMUX_PANE`. The one place the env→id mapping lives —
/// the renderer and reload both resolve through here.
pub fn pane_from_env_value(mux: MuxName, raw_env: &str) -> PaneId {
    match mux {
        MuxName::Zellij => raw_env
            .parse::<u64>()
            .map(crate::mux::zellij::pane_topology::ZellijPaneId::Terminal)
            .map(PaneId::from)
            .unwrap_or_else(|_| PaneId::from_parts(mux, format!("terminal_{raw_env}"))),
        MuxName::Tmux => PaneId::from_parts(mux, raw_env),
    }
}

/// Every multiplexer's per-pane env var: the keys [`own_pane_id`] and [`ambient_pane_id`] read,
/// and the pane identity a workflow step command or loop child drops.
pub(crate) const PANE_ENV_KEYS: [&str; 2] = ["ZELLIJ_PANE_ID", "TMUX_PANE"];

/// The multiplexer's per-pane env var — the one place the key mapping lives.
fn pane_env_key(mux: MuxName) -> &'static str {
    match mux {
        MuxName::Zellij => PANE_ENV_KEYS[0],
        MuxName::Tmux => PANE_ENV_KEYS[1],
    }
}

/// This process's normalized pane id, read from the multiplexer's per-pane env
/// var via `pane_from_env_value`. `None` outside a pane.
pub fn own_pane_id(mux: MuxName) -> Option<PaneId> {
    let raw = crate::utils::env::var(pane_env_key(mux))
        .ok()
        .filter(|raw| !raw.is_empty())?;
    Some(pane_from_env_value(mux, &raw))
}

/// This process's normalized pane id probed from whichever multiplexer's
/// per-pane env var is present — Zellij first, so a tmux nested inside a
/// Zellij pane still stamps the outer room's pane. The ambient stamp agent
/// hooks and script asks share; `None` outside any mux pane (CI, cron, a
/// detached shell).
pub fn ambient_pane_id() -> Option<PaneId> {
    own_pane_id(MuxName::Zellij).or_else(|| own_pane_id(MuxName::Tmux))
}

#[derive(Clone, Debug)]
pub struct SidebarPaneOptions {
    /// The room's runtime paths, where the mount proof reads heartbeats.
    pub runtime: crate::disk::paths::RuntimePaths,
    pub session_name: String,
    pub workspace_id: WorkspaceId,
    /// The workspace root behind `workspace_id` — with it, the identity pin a
    /// Zellij birth stamps on the spawned server so every pane inherits it
    /// (tmux pins through [`SessionOptions`] at `new-session` instead).
    pub project_root: PathBuf,
    /// Adapter-owned enrichment environment for the Zellij server birth.
    /// tmux carries the same map through [`SessionOptions`].
    pub extra_env: std::collections::BTreeMap<String, String>,
    pub cwd: PathBuf,
    /// The single room-wide target freshly-born and live panes converge to.
    pub target: SidebarTarget,
    /// Maximum share when rendering the target on Zellij's native step grid.
    pub max_percent: u16,
    /// The launching terminal's probed `(cols, rows)`. tmux reconcile uses it
    /// as the width basis when the session has no sized client, normalizing
    /// detached geometry to it first. `None` when the launch had no tty or the
    /// caller's terminal is unrelated to the session's clients (reload).
    pub detected_view_size: Option<(u16, u16)>,
    pub rimz_bin: PathBuf,
    /// True only for a fresh room birth whose session was absent before
    /// `ensure_session`, letting tmux repurpose the pristine first pane into the
    /// sidebar and split the work shell at its final width. Reattach and
    /// sidebar recovery keep this false so a live shell is never respawned.
    pub pristine_birth: bool,
    pub config: crate::config::MultiplexerConfig,
    /// Prior team cohorts and resumed root agents the reborn session re-seeds,
    /// one tab each, so a rebirth comes back where the user left off instead of
    /// empty. Empty on every launch that births nothing to restore (first
    /// start, healthy reattach) — then the birth is exactly the bare working
    /// room. Built from the durable agent rollup by the rebirth recovery
    /// planner (`crate::harness::rebirth::plan_recovery`); the backend seeds
    /// the tabs and stays ignorant of agents and the store.
    pub resume_tabs: Vec<ResumeTab>,
    /// One-shot render-cadence override passed to newly spawned sidebars. This
    /// is intentionally not persisted; crash recovery rebuilds argv from
    /// workspace state and returns to `[sidebar].refresh_ms`.
    pub refresh_ms: Option<u16>,
}

impl SidebarPaneOptions {
    /// Build options for a recorded live room (background-view maintenance,
    /// explicit reopen, or reload/sidebar repair), with no caller terminal
    /// geometry or birth-only resume state.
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

/// Minimal room identity and width policy for structural convergence.
#[derive(Clone, Debug)]
pub struct WidthSyncOptions {
    pub session_name: String,
    pub workspace_id: WorkspaceId,
    pub target: SidebarTarget,
    pub max_percent: u16,
}

/// The `rimz sidebar serve` argv after the program name — the one spelling
/// every spawn path uses (tmux split + after-new-window hook, Zellij new-pane,
/// Zellij layout KDL). `recovery::is_sidebar_serve` matches leaked serve
/// processes against this shape; keep them in lockstep.
pub(crate) fn sidebar_serve_args(mux: MuxName, opts: &SidebarPaneOptions) -> Vec<String> {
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

/// One resumed agent or restored team tab the reborn session re-seeds: a fresh
/// tab running its pane layout, keeping resumed conversations idle (no
/// auto-prompt, no new token spend until the user types). Pure data — the
/// backend seeds `{layout, cwd, env}` and knows nothing of agents or the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeTab {
    /// Short display and view label, e.g. `coder` or `#feature-migration`. Used
    /// as the Zellij tab / tmux window name; multiple tabs may share a label.
    pub label: String,
    /// The cwd every resumed pane in the tab runs in.
    pub cwd: PathBuf,
    /// Environment applied to every command pane in the tab (the pane identity
    /// pin), the same way `TabOptions.env` applies to a live tab.
    pub env: BTreeMap<String, String>,
    /// At least one pane. Resume panes run the supervised exec
    /// wrapper, e.g. `["<rimz>", "agents", "exec", "claude", "--request-file",
    /// "<path>"]`, so a resumed agent gets the same launch-env injection as a
    /// fresh launch.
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

/// Why a planned resume tab was not seen open in its session.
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

/// A planned or live tab reduced to what resume confirmation compares: its
/// normalised name and its panes besides sidebar chrome.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ResumeTabShape {
    name: String,
    panes: usize,
}

/// Confirm planned resume tabs per name: all plans of a name confirm only when
/// each can claim a distinct live tab of that name holding at least its panes.
/// Confirmation cannot tell which namesake failed, and a wrong claim drops a
/// never-opened agent from the pending record.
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
        // Team labels are unique in a recovery plan, so every namesake group
        // shares one pane shape (one-pane flat agents).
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

/// An interactive palette job addressed to one room and its opening client,
/// with the `[theme.display.popup]` settings it is sized by, as written.
#[derive(Clone, Debug, Default)]
pub struct PopupRequest {
    pub session_name: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub client: Option<String>,
    pub anchor_pane: Option<PaneId>,
    pub size: crate::config::PopupConfig,
}

#[derive(Clone, Debug, Default)]
pub struct SplitPaneOptions {
    pub target: SplitTarget,
    pub cwd: Option<String>,
    pub command: Option<Vec<String>>,
    /// Pane display title, not a short tab label, kept while
    /// foreground children churn. See [`PaneCmd::name`] for the tests that
    /// read it.
    pub title: Option<crate::pane::PaneTitle>,
    /// Close the pane when its command exits on either backend, regardless of
    /// user retention. On tmux the printed pane is pinned to `remain-on-exit off`;
    /// a failed pin only warns. `false` leaves retention unchanged.
    pub close_on_exit: bool,
    pub env: BTreeMap<String, String>,
    pub placement: SplitPlacement,
    /// Move focus to the new pane. `false` leaves focus on the splitting pane
    /// (the target pane, when set) — the `--bg` launch path.
    pub focus: bool,
}

impl SplitPaneOptions {
    /// The command projection of `pane` launched in `cwd`; every other field
    /// keeps its default and the caller states its own policy by struct update.
    pub fn from_command(pane: &PaneCmd, cwd: &std::path::Path) -> Self {
        Self {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            command: Some(pane.argv.clone()),
            title: pane.name.clone(),
            ..Self::default()
        }
    }
}

/// A companion append never asks the caller to retry after opening a pane.
/// Errors distinguish preparation, when no payload ran, from a failed spawn
/// command or reply, when a payload may be running; see [`CompanionAppendErr`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompanionPaneAppend {
    /// The payload was spawned, even when the backend printed no pane id.
    Opened,
    /// No payload ran: no work pane, an unsuitable layout, insufficient stack
    /// room, or background placement unavailable on this backend version.
    Full,
}

/// The phase of a companion append failure, preserving the underlying mux error.
#[derive(Debug, thiserror::Error)]
pub enum CompanionAppendErr {
    /// A step before the spawn command failed; no payload ran.
    #[error(transparent)]
    BeforeSpawn(MuxErr),
    /// The spawn command or reading its reply failed; a payload may be running.
    #[error(transparent)]
    Spawn(MuxErr),
}

/// Mux context used to resolve a pane split.
///
/// On Zellij, `Ambient` and `Pane` address the session the caller's own pane
/// sits in and fail with [`MuxErr::NoSessionToAddress`] outside a pane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SplitTarget {
    /// Use the caller's current mux context.
    #[default]
    Ambient,
    /// Split relative to a pane in the caller's current mux context.
    Pane(PaneId),
    /// Target an out-of-pane session without a pane anchor.
    Session(String),
    /// Split relative to a pane in an explicit out-of-pane session.
    SessionPane {
        session_name: String,
        pane_id: PaneId,
    },
}

impl SplitTarget {
    pub fn session_name(&self) -> Option<&str> {
        match self {
            Self::Session(session_name) | Self::SessionPane { session_name, .. } => {
                Some(session_name)
            }
            Self::Ambient | Self::Pane(_) => None,
        }
    }

    pub fn pane_id(&self) -> Option<&PaneId> {
        match self {
            Self::Pane(pane_id) | Self::SessionPane { pane_id, .. } => Some(pane_id),
            Self::Ambient | Self::Session(_) => None,
        }
    }
}

/// Placement of a new pane relative to its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitPlacement {
    /// A new neighbour beside the target, or its whole stack. Defaults to `Right`.
    Directional(SplitDirection),
    /// A replacement or lane resume: rejoin a tmux stack; directional on Zellij.
    Rejoin(SplitDirection),
    /// One expanded member: a native Zellij stack or tmux pane marks and hooks.
    Stacked,
}

impl Default for SplitPlacement {
    fn default() -> Self {
        Self::Directional(SplitDirection::default())
    }
}

/// Where a new pane lands relative to the pane it splits.
///
/// `Left` and `Right` create side-by-side panes separated by a vertical
/// divider; `Down` creates rows separated by a horizontal divider. On backends
/// whose native split cannot insert left of an anchor (Zellij), `Left` splits
/// to the right of the anchor instead, preserving full height and half the
/// anchor's width without disturbing siblings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SplitDirection {
    Left,
    #[default]
    Right,
    Down,
}

/// Inputs for [`MuxBackend::ensure_presence_plugin`] — one session's presence
/// push channel. The caller resolves the artifact
/// ([`zellij::presence_plugin_path`]) and the `rimz` the plugin pokes; the
/// backend owns the load verbs and the version gate. The constructor owns the
/// config projection.
#[derive(Clone, Debug)]
pub struct PresencePluginOptions {
    pub session_name: String,
    /// The workspace the plugin pokes (`rimz sidebar wake --workspace-id …`),
    /// pinned at load so the poke never depends on the plugin host's cwd.
    pub workspace_id: WorkspaceId,
    /// The presence-plugin wasm to load.
    pub wasm: PathBuf,
    /// Stable absolute `rimz` pointer the plugin runs, insulating the poke from
    /// the host PATH without changing the plugin configuration per build.
    pub rimz_bin: PathBuf,
    /// Resolved machine keymap installed by each client replica.
    pub keymap: RoomKeymap,
    /// Room context for user commands that have no session-name argument.
    pub project_root: PathBuf,
    /// Session-scoped options the plugin re-asserts through `reconfigure`,
    /// where values are absolute rather than CLI-XORed with `config.kdl`.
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

/// One long-lived process hosted in a managed background view (`dashboard` or
/// `rimzd`), tiled side by side to the right of the view's docked sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostPane {
    /// Host argv, program first.
    pub argv: Vec<String>,
    /// Working directory the host runs in. The Claude host runs from the project
    /// root so `--spawn=worktree` carves new sessions off the canonical repo (not
    /// the current worktree); the broker runs from the worktree — so each pane
    /// carries its own cwd.
    pub cwd: PathBuf,
}

/// One command pane in a caller-built tab layout. The caller owns semantic
/// identity (agent exec wrapper vs shell); backends run argv and project the
/// optional name into their native pane-title mechanism.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneCmd {
    pub argv: Vec<String>,
    /// Pane display title, independent of the tab's short label. Tests find
    /// panes by this value: `common::room::bind_child_panes` matches the
    /// `--name` the trace shim records, and `backend::tmux::title` reads
    /// `@rimz_title` back, so a change to what it carries greps
    /// `crates/rimz/tests/integration` for `"--name"` and `@rimz_title`.
    pub name: Option<crate::pane::PaneTitle>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayoutColumn {
    pub panes: Vec<PaneCmd>,
    /// Keep one member expanded, opening a collapsed member on focus.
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
    /// The pane holding focus inside the tab once it opens, counted in layout
    /// order (columns left to right, rows top to bottom). `0` is the leading
    /// pane; an index past the last pane leaves focus on the leading pane.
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

    /// `focused_pane` when it names a pane in this layout, else the leading pane.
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
    /// Environment applied to every command pane in the tab.
    pub env: BTreeMap<String, String>,
    pub title: String,
    pub panes: LayoutPanes,
    pub focus: bool,
    pub dock_sidebar: bool,
    /// Open immediately after the view containing this pane. `None` appends.
    /// Placement is best-effort; an unsupported move leaves the view appended.
    pub after: Option<PaneId>,
    pub sidebar: SidebarPaneOptions,
}

/// A managed background view (`dashboard` or `rimzd`) to birth with a room or
/// open into a running one.
///
/// Every background view is born `sidebar | pane_0 | pane_1 | ...` — plain
/// tiled panes side by side, with the first pane focused inside the view.
/// When `lead` is true (`dashboard`), the view leads the room's tab/window
/// list (position 0: born first on Zellij <= 0.45, moved left while detached on
/// Zellij 0.46+, swapped to index 0 on tmux); otherwise (`rimzd`) it trails the
/// birth tabs or appends on late open.
#[derive(Clone, Debug)]
pub struct DaemonView {
    /// View name. Doubles as the idempotency key: a live view by this name
    /// suppresses a relaunch.
    pub name: String,
    /// Managed panes tiled side by side to the right of the sidebar. Must be
    /// non-empty; the first pane takes focus inside the view.
    pub panes: Vec<HostPane>,
    /// Whether this view leads the session's tab/window list (position 0).
    pub lead: bool,
}

/// Options for launching a managed background view (`dashboard` or `rimzd`)
/// into a single dedicated, named *view* of a session — a tmux window or a
/// Zellij tab — out of the user's focus. Born `sidebar | pane_0 | pane_1 | ...`
/// with plain tiled panes side by side. On tmux, views with `view.lead` swap to
/// position 0; non-leading views and all Zellij late adds append.
#[derive(Clone, Debug)]
pub struct BackgroundViewOptions {
    /// View spec shared with `open_sidebar`'s birth-layout background views.
    pub view: DaemonView,
    /// The global sidebar docked on the view's left. Carries the session name
    /// (which is also the view's session), the workspace identity, the birth
    /// width verdict, and the `rimz` bin the sidebar renderer runs.
    pub sidebar: SidebarPaneOptions,
}

/// Outcome of [`MuxBackend::open_background_view`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundViewLaunch {
    /// A view by this name was already present; nothing was launched.
    AlreadyRunning,
    /// A fresh view was launched.
    Launched,
    /// The session needs an attached client before a view can be launched.
    Deferred,
}

/// Outcome of [`MuxBackend::show_view`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewShown {
    /// A view of that name is now the one shown.
    Shown,
    /// No view bears that name.
    Absent,
    /// No client could be shown anything; nothing was looked up.
    NoClient,
}

/// Health verdict for a backend session. [`MuxBackend::probe_session_health`]
/// returns a read-only verdict; [`MuxBackend::ensure_clean_session`] adds
/// `Reborn` when it rebirthed a safely-rebuildable room into a clean one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionHealth {
    /// Clean and running — or absent, with nothing to heal.
    Healthy,
    /// Was auto-rebuildable; a rebirth brought it back clean and running.
    Reborn,
    /// Stuck and needs an explicit reset: a rebirth could not clear an
    /// absent/exited room.
    Stuck,
    /// Live according to the session roster, but failed a bounded native
    /// control-plane probe. Callers must not attach or destructively recover
    /// this room without explicit user consent.
    Unresponsive,
}

/// Read-only liveness of one named session on a backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionLiveness {
    /// Running and attachable.
    Live,
    /// Present only as a backend resurrection record.
    Exited,
    /// No session by this name exists.
    Absent,
}

/// Backend-neutral mux operations. Every Zellij/tmux command lives behind
/// one of these methods.
pub trait MuxBackend: Send + Sync {
    /// Open an interactive palette, closing it when its command exits. The
    /// backend reads the room's pane area once, bounded, and sizes the popup
    /// by `request.size`; an unknown area opens it at the percentages alone.
    fn open_popup(&self, _request: &PopupRequest) -> Result<()> {
        Err(MuxErr::Output {
            program: self.name().to_string(),
            reason: "popups are not supported".to_owned(),
        })
    }

    /// Pin a pane to close when its command exits, whatever the user's retention
    /// setting. The default is for backends whose managed panes already close on exit.
    fn close_pane_on_exit(&self, _pane: &PaneId) -> Result<()> {
        Ok(())
    }

    /// Read hidden, non-manual views lagging the current attached view.
    fn lagging_views(&self, _session: &str) -> Result<Option<LaggingViews>> {
        Ok(None)
    }

    /// Freshly check whether a jump destination needs fitting.
    fn lagging_view(&self, _session: &str, _pane: &PaneId) -> Result<Option<LaggingView>> {
        Ok(None)
    }

    /// Fit views and their sidebars in order, preserving autosize policy.
    fn fit_views(
        &self,
        views: &[crate::ids::ViewId],
        _target: ViewSize,
        _sidebar_cols: std::num::NonZeroU16,
    ) -> Result<Vec<ViewFit>> {
        Ok(views.iter().map(|_| ViewFit::Skipped).collect())
    }

    fn name(&self) -> MuxName;
    fn ensure_session(&self, opts: &SessionOptions) -> Result<()>;
    /// Attach to a live session with the configured client options, without creating a missing one.
    fn attach_command(&self, name: &str, config: &crate::config::MultiplexerConfig) -> CommandSpec;
    /// Whether this backend version can drop or refuse a freshly attaching client.
    fn attach_may_drop_early(&self) -> bool {
        false
    }
    /// Attach to a live session without creating a missing session.
    fn attach_existing_command(&self, name: &str) -> CommandSpec;
    /// Attach a browser broadcast client without granting mux input where the
    /// backend supports that distinction.
    fn attach_readonly_command(&self, name: &str) -> CommandSpec;
    fn detach(&self, name: &str) -> Result<()>;
    /// Force-remove a session by name. A missing session is success — the goal
    /// state is "no session by that name", so callers can retire a stale or
    /// renamed session idempotently.
    /// A denied socket connect is an error, never successful removal.
    fn kill_session(&self, name: &str) -> Result<()>;
    fn list_sessions(&self) -> Result<Vec<String>> {
        self.list_sessions_within(LIST_SESSIONS_TIMEOUT)
    }
    fn list_sessions_within(&self, timeout: Duration) -> Result<Vec<String>>;
    /// Classify one named session without folding backend failures into
    /// absence. Backends without a resurrection state use their live-session
    /// list as the liveness truth.
    /// A denied socket connect is an error, never absence.
    fn session_liveness(&self, name: &str) -> Result<SessionLiveness> {
        let sessions = self.list_sessions_within(LIST_SESSIONS_TIMEOUT)?;
        Ok(if sessions.iter().any(|session| session == name) {
            SessionLiveness::Live
        } else {
            SessionLiveness::Absent
        })
    }
    /// The session's per-session server-socket name when it differs from
    /// `name`, or `None` when the backend names its server socket after `name`
    /// or has no per-session server socket. Zellij 0.46+ names its server
    /// socket by a random 12-character session ID (`zellij --server <dir>/<id>`);
    /// callers that match a lingering server process after [`Self::kill_session`]
    /// drops the session index row snapshot this beforehand.
    fn server_socket_name(&self, name: &str) -> Option<String> {
        let _ = name;
        None
    }
    /// Read a backend push-channel roster as a liveness latency hint. `None` or
    /// a missing pane id permits escalation to mux truth; neither proves pane
    /// absence for a destructive decision.
    fn cached_pane_roster(
        &self,
        session: &str,
        workspace_id: &WorkspaceId,
    ) -> Option<CachedPaneRoster> {
        let _ = (session, workspace_id);
        None
    }

    /// Read a backend push-channel client view and its producer timestamp
    /// `(produced_at_ms, ClientView)` from `runtime` when it is fresh and not
    /// withheld, joining backend-owned per-client input and mode records.
    /// Backends without a pushed client channel return `None`.
    fn cached_client_view(
        &self,
        runtime: &crate::disk::paths::RuntimePaths,
        session: &str,
    ) -> Option<(u64, ClientView)> {
        let _ = (runtime, session);
        None
    }
    fn list_panes(&self, opts: PaneListOptions) -> Result<PaneListing>;
    /// Read live content geometry within the caller's budget; absent panes return `None`, zero
    /// dimensions pass through.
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

    /// Append unfocused to a companion view's single stack, founding it on a lone work pane.
    /// The target identifies the view through any pane, including its sidebar;
    /// the backend splits its bottom-most work pane only when the open member
    /// will retain at least 10 content rows. No balancing or geometry confirmation
    /// follows the split. Zoomed, fullscreen, suppressed and mixed layouts are full.
    /// [`CompanionAppendErr::BeforeSpawn`] guarantees no payload ran;
    /// [`CompanionAppendErr::Spawn`] means the spawn command or reading its reply
    /// failed and a payload may be running.
    fn append_companion_pane(
        &self,
        opts: SplitPaneOptions,
    ) -> std::result::Result<CompanionPaneAppend, CompanionAppendErr>;
    /// Focus `pane`. Zellij pane ids are session-scoped, so callers outside a
    /// room pane pass `Some(session)`; with `None` the Zellij backend names the
    /// caller's own `ZELLIJ_SESSION_NAME` and returns
    /// [`MuxErr::NoSessionToAddress`] where there is none. tmux ignores the
    /// session because pane ids are server-global.
    fn focus_pane(&self, pane: &PaneId, session: Option<&str>) -> Result<()>;
    /// Focus `pane` only for clients currently viewing `source`.
    ///
    /// Zellij routes this through the presence plugin so focus addresses the
    /// clicking or stranded client directly without relying on CLI
    /// last-active-client routing. Backends without source-addressed focus
    /// delegate to [`Self::focus_pane`].
    fn focus_pane_from(
        &self,
        pane: &PaneId,
        _source: &PaneId,
        session: &str,
        _runtime: &crate::disk::paths::RuntimePaths,
    ) -> Result<()> {
        self.focus_pane(pane, Some(session))
    }
    /// Toggle fullscreen for `pane`. Both backends address `pane` directly;
    /// Zellij requires `Some(session)` because its pane ids are session-scoped,
    /// while tmux ignores `session` because pane ids are server-global.
    fn toggle_fullscreen(&self, pane: &PaneId, session: Option<&str>) -> Result<()>;
    /// Move one sidebar pane toward an absolute target. Zellij performs one
    /// native relative step; tmux can apply the target exactly.
    fn nudge_sidebar_width(
        &self,
        session: &str,
        pane: &PaneId,
        current_cols: u16,
        target_cols: u16,
    ) -> Result<()>;
    /// Record the absolute target inherited by sidebars born later in the
    /// session. Zellij layouts read the room override directly.
    fn record_sidebar_width_default(&self, session: &str, cols: u16) -> Result<()>;
    /// Apply a resolved room keymap; Zellij installs it through its plugin.
    fn apply_room_keymap(
        &self,
        _keymap: &crate::config::keys::RoomKeymap,
        _rimz_bin: &std::path::Path,
    ) -> Result<()> {
        Ok(())
    }
    /// Fail unless `session`'s authoritative listing holds `pane`. Zellij exits
    /// 0 for an absent `--pane-id` and tmux ids reach every session on the
    /// server, so neither write proves the pane is in the room; an explicit
    /// pane read or write checks first. A pane counts in any state the
    /// session still holds it, so Zellij overrides this to include held and
    /// exited panes, which its pane listing omits.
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
    /// Pane reads and writes always name the pane's session. Zellij pane ids
    /// are session-scoped, and a session-less action from a caller outside any
    /// pane exits 0 without doing anything once two sessions are live, so the
    /// caller's environment is never trusted to pick the session; tmux ignores
    /// it because pane ids are server-global.
    ///
    /// `Some(n)` returns the last `n` lines of scrollback plus screen, after
    /// trailing blank rows are removed. `None` returns the visible screen
    /// unchanged. A trailing newline is preserved when the backend supplied it.
    /// A backend that receives no reply returns `Err`. `Ok` with empty
    /// `raw_text` means the pane is blank.
    fn capture_pane(
        &self,
        pane: &PaneId,
        session: &str,
        lines: Option<u16>,
        ansi: bool,
    ) -> Result<PaneCapture>;
    fn send_keys(&self, pane: &PaneId, session: &str, text: &str) -> Result<()>;
    fn send_key(&self, pane: &PaneId, session: &str, key: NamedKey) -> Result<()>;
    /// Inject `text` into the pane as one bracketed paste (`ESC[200~` …
    /// `ESC[201~`), so an agent composer takes the whole payload as pasted
    /// content and a following submit Enter reads as a keystroke instead of a
    /// folded newline. Logical LF and CRLF line endings are carried as CR
    /// inside the paste, matching terminal paste behavior and what agent
    /// composers recognize as a newline. Use only on panes running a TUI with
    /// bracketed-paste mode enabled (agent REPLs) — a bare shell renders the
    /// markers literally, so the raw [`Self::send_keys`] path stays for generic
    /// pane sends. The submit Enter is not included; callers follow with
    /// [`Self::send_key`] so the trailing `\r` lands outside the paste.
    fn paste_text(&self, pane: &PaneId, session: &str, text: &str) -> Result<()>;
    /// Birth the session's working view with its sidebar. Launch calls it for a
    /// session it is creating, and for an existing session only when an
    /// [`ReconcileScope::AddMissing`] pass deferred an add (a detached Zellij
    /// room, which this rebirths). Leading `background_views` (`lead: true`,
    /// i.e. `dashboard`) are born at position 0 with the working/resumed view
    /// focused, while non-leading views (`rimzd`) trail the birth tabs. tmux
    /// ignores `background_views` (it opens them via
    /// [`Self::open_background_view`]). Only `rimz start` supplies background
    /// views; other launches pass `&[]` and birth the working view alone.
    fn open_sidebar(
        &self,
        opts: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> Result<()>;
    /// Read-only health verdict for `name`'s room. Zellij requires a live
    /// session to answer a bounded native control-plane probe; an exited
    /// session is [`SessionHealth::Stuck`], and an absent session is healthy
    /// because birth can create it. tmux has no resurrection or per-session
    /// actor that can wedge independently of its session roster, so the default
    /// is always [`SessionHealth::Healthy`]. `rimz doctor` reports this;
    /// [`Self::ensure_clean_session`] acts on it. Never mutates the session.
    fn probe_session_health(&self, name: &str) -> Result<SessionHealth> {
        let _ = name;
        Ok(SessionHealth::Healthy)
    }
    /// Whether an abrupt agent-wrapper exit should be treated as a deliberate
    /// pane/tab close inside a session that `list-sessions` still reports live.
    /// If the session is absent from the backend's live list, the wrapper
    /// preserves the agent for recovery. The sidebar producer asks the same
    /// question before it drops an agent from the recovery roster, so a failed
    /// listing reading as "not listed" is load-bearing for both callers.
    fn session_accepts_agent_close(&self, name: &str) -> bool {
        self.list_sessions()
            .map(|sessions| sessions.iter().any(|session| session == name))
            .unwrap_or(false)
    }
    /// Guarantee the next [`Self::attach_command`] lands on a live, running
    /// room. Probe `opts.session_name`; a live, responsive room is left
    /// untouched ([`SessionHealth::Healthy`]); a live room that does not answer
    /// the bounded control-plane probe returns [`SessionHealth::Unresponsive`]
    /// and must be preserved; an absent or exited one is (re)birthed from the
    /// layout ([`SessionHealth::Reborn`]); a room that a rebirth still cannot
    /// make live returns [`SessionHealth::Stuck`] so the caller can reset it on
    /// an attached terminal or direct the user to `rimz reset`.
    /// This is the authoritative pre-attach gate that the best-effort sidebar
    /// launch cannot bypass. A socket path overflow, or a command that outlives
    /// its deadline, returns an error and reset is not offered. tmux has no
    /// resurrection, so the default is a no-op `Healthy`.
    fn ensure_clean_session(
        &self,
        opts: &SidebarPaneOptions,
        background_views: &[DaemonView],
    ) -> Result<SessionHealth> {
        let _ = (opts, background_views);
        Ok(SessionHealth::Healthy)
    }
    /// Remove the backend's on-disk resurrection cache for `name`, returning the
    /// paths removed (for the `rimz reset` report). tmux has no such cache, so the
    /// default removes nothing. Best-effort: a missing or unreadable cache is not
    /// an error.
    fn purge_resurrection_cache(&self, name: &str) -> Vec<PathBuf> {
        let _ = name;
        Vec::new()
    }
    /// Return the backend's cache root and resurrection-cache paths under it
    /// for `name` without removing them, so crash forensics can archive the
    /// dead incarnation under its cache-relative path before a same-name
    /// rebirth overwrites it. tmux has no such cache.
    fn resurrection_cache_paths(&self, name: &str) -> Option<(PathBuf, Vec<PathBuf>)> {
        let _ = name;
        None
    }
    /// Converge every view (Zellij tab / tmux window) toward one healthy sidebar
    /// per working view, within `scope`. [`ReconcileScope::Full`]: in a working
    /// view close duplicate or unresponsive sidebar panes (those `live` does not
    /// claim) and re-add one if none survived; in an orphan sidebar-only view (no
    /// working pane, no daemon host) close every sidebar pane so a wedged
    /// renderer that never self-closed collapses with its view.
    /// [`ReconcileScope::AddMissing`] only adds to an occupied view with no
    /// sidebar pane; [`ReconcileScope::MountMissing`] adds the same and repairs
    /// no geometry of a sidebar it did not add;
    /// [`ReconcileScope::CloseDuplicates`] only closes the duplicates beside a
    /// claimed sidebar. Views with daemon hosts are occupied too. All in place,
    /// without disturbing working panes. In-place adds and
    /// repairs size to each view's live target: the room override verbatim,
    /// otherwise the configured percentage capped at `max_cols`. One best-effort
    /// pass: the first failed verdict stops execution and counts it and every
    /// remaining one as failed; each failed add, mount-proof cleanup kill, or
    /// close is also listed in [`SidebarRecovery::failures`]. Zellij keeps
    /// completed counts on post-execution read failures, adds one failure, and
    /// still attempts focus restoration before returning the report. Unlike
    /// [`Self::open_sidebar`], this never deletes or recreates the session.
    /// Samples `live` exactly once after the native pane listing used by the
    /// planner, before planning and before any sidebar add, close, or Zellij's
    /// pre-execution geometry repair.
    fn reconcile_sidebars(
        &self,
        opts: &SidebarPaneOptions,
        live: &dyn SidebarLivenessSource,
        scope: ReconcileScope,
    ) -> Result<SidebarRecovery>;
    /// Close duplicate sidebar panes in `session_name`: the host's heal. Lists
    /// the session's panes as [`Self::reconcile_sidebars`] does, samples `live`
    /// exactly once after that listing, plans [`ReconcileScope::CloseDuplicates`],
    /// and runs only its closes, so it never adds, replaces, or closes a view's
    /// last sidebar. It re-asserts no hook or width, reads no build, proves no
    /// mount, and converges no geometry. A failed close stops the pass and is
    /// listed in [`SidebarRecovery::failures`]. Zellij then returns a single
    /// viewed client to its tab's work pane, as reconcile does after a close.
    fn close_duplicate_sidebars(
        &self,
        session_name: &str,
        workspace_id: &WorkspaceId,
        live: &dyn SidebarLivenessSource,
    ) -> Result<SidebarRecovery>;
    /// Launch the daemon dashboard in one dedicated, named background view (tmux
    /// window / Zellij tab) of an existing session, born `sidebar | content |
    /// hosts…`, and out of the user's focus. tmux puts the window first and
    /// preserves the active window; a Zellij late add appends without taking focus.
    /// Idempotent: a second call while a view of that name is present launches
    /// nothing. tmux still re-asserts its first position; Zellij leaves it alone.
    /// The view never gates correctness — a failure here leaves the room intact.
    fn open_background_view(&self, opts: &BackgroundViewOptions) -> Result<BackgroundViewLaunch>;
    /// Open one user-facing tab/window with a caller-built pane layout. Most
    /// callers include the global sidebar by backend convention: tmux relies on
    /// the session's `after-new-window` hook; Zellij renders it into the tab
    /// layout. A caller-built layout can opt out through [`TabOptions::dock_sidebar`].
    fn open_tab(&self, opts: &TabOptions) -> Result<()>;
    /// Show the first view of `session`, in the backend's native order, whose
    /// name with RimZ's status glyph suffix stripped equals `name`. It never
    /// creates a view, and a failed lookup is an error, never
    /// [`ViewShown::Absent`]. tmux selects the session's current window, so
    /// every client of the session follows, and never reports
    /// [`ViewShown::NoClient`]. Zellij moves a client focused on a terminal
    /// pane, and reports [`ViewShown::NoClient`] when there is none.
    fn show_view(&self, session: &str, name: &str) -> Result<ViewShown>;

    /// Whether each tab a birth seeded is open in `session`, one result per
    /// tab in order. Live tabs count by name, without sidebar chrome and exited
    /// panes, and on tmux only the windows RimZ owns (`@rimz_tab_base` set). A
    /// name planned once confirms when a live tab of that name holds at least
    /// its panes (`Absent` or `ShortOfPanes` otherwise). A name planned
    /// several times confirms all its plans only when as many live tabs of
    /// that name hold their panes (`IncompleteNamesakes` for each otherwise).
    /// Waits a bounded time for a layout still materializing, and reads tab
    /// structure only, never pane content.
    /// Expiring that wait after a successful listing preserves its last
    /// observed outcomes; any other listing failure, including an initial
    /// timeout, leaves every tab unconfirmed.
    fn confirm_resume_tabs(
        &self,
        session: &str,
        tabs: &[ResumeTab],
    ) -> Vec<std::result::Result<(), ResumeTabUnconfirmed>>;

    /// Rename the tab/window containing `anchor`. The pane anchor keeps the
    /// cross-backend seam stable: tmux can address its window through a pane
    /// directly, while Zellij resolves the pane's stable tab id before using
    /// its by-id rename action. The intent distinguishes a launch claim,
    /// temporary status, resting name, and release to inherited naming.
    ///
    /// A projected intent (Status, Rest, Release) is a compare-and-set: it
    /// applies only while the tab still bears the name it was projected from,
    /// so a stale projection never overwrites a newer rename such as a launch
    /// claim; a miss returns `Ok` and the next projection starts from the fresh
    /// name. tmux checks and writes in one server command list. Zellij has no
    /// conditional rename: it compares in the listing that resolves the tab,
    /// leaving one action round trip between check and write.
    fn rename_tab(
        &self,
        session: &str,
        anchor: &PaneId,
        name: &str,
        intent: tab_name::TabNameIntent,
    ) -> Result<()>;
    /// Close one pane by normalized id. A stop closing an agent's pane reports a failure;
    /// cleanup callers (a finished supervised run, a wrapper closing its own pane) treat
    /// it as best-effort.
    fn close_pane(&self, session: &str, pane: &PaneId) -> Result<()>;
    /// Close the tab or window holding `pane`, with every pane in it, floating ones
    /// included. Closing a session's last tab or window ends the session. Zellij resolves
    /// the tab's stable id from one listing, never its position.
    fn close_tab_of_pane(&self, session: &str, pane: &PaneId) -> Result<()>;
    /// Close any floating panes sharing `anchor`'s view, returning the closed
    /// pane ids. A self-closing sidebar uses this to tear down multiplexer
    /// overlays that would otherwise keep an empty view alive. Zellij and tmux
    /// 3.7+ implement it; the default covers backends without floating panes.
    fn close_view_floating_panes(&self, session: &str, anchor: &PaneId) -> Result<Vec<PaneId>> {
        let _ = (session, anchor);
        Ok(Vec::new())
    }
    /// Load the session's presence plugin — the push channel that nudges the
    /// sidebar producer off its pane poll. A latency hint layered over the
    /// poll truth, so failure costs freshness only and callers never block on
    /// it. Zellij implements it; the default no-op covers tmux, whose
    /// control-mode `PresenceWatch` already pushes. With `converge`, Zellij
    /// also retires stale instances once a current replacement proves it is
    /// publishing topology.
    fn ensure_presence_plugin(&self, _opts: &PresencePluginOptions) -> Result<()> {
        Ok(())
    }
    fn version(&self) -> Result<String>;
}

/// Construct a boxed backend for the named multiplexer.
pub fn backend_for(mux: MuxName) -> Box<dyn MuxBackend> {
    match mux {
        MuxName::Zellij => Box::new(ZellijBackend::default()),
        MuxName::Tmux => Box::new(TmuxBackend::default()),
    }
}

/// Run `spec` once for its version string and memoize it in `cache`.
/// Backend version probes are trivial and want raw stdout even on a nonzero
/// status, so they use the raw-output path rather than the bounded mux runner.
pub(super) fn memoized_version(cache: &OnceLock<String>, spec: &CommandSpec) -> Result<String> {
    if let Some(cached) = cache.get() {
        return Ok(cached.clone());
    }
    let output = spec.output_raw()?;
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(cache.get_or_init(|| raw).clone())
}

pub(crate) fn ensure_pane_backend(pane: &PaneId, expected: MuxName) -> Result<()> {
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

/// Decide [`MuxBackend::require_pane_in_session`] from the panes `session`
/// holds, or from the error that kept them from being read.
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

pub(crate) fn capture_tail(raw_text: String, max_lines: Option<u16>) -> (String, Vec<String>) {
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

/// Whether a live multiplexer session's host processes are visible in this
/// process's Linux PID namespace (proving that this caller may stamp
/// `WorkspaceRecord::host_pid_ns` on live-room re-record or attach).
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
            && proc.cmdline.contains("sidebar")
            && (proc.cmdline.contains(ws) || proc.cmdline.contains(session_name))
            && pid_in_current_ns(proc.pid)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attended_until_uses_only_the_viewing_clients_clocks() {
        use crate::ids::MuxClientId;

        let pane = PaneId::from_parts(MuxName::Tmux, "%1");
        let other = PaneId::from_parts(MuxName::Tmux, "%2");
        let a = MuxClientId::Tmux("a".to_owned());
        let b = MuxClientId::Tmux("b".to_owned());
        let mut view = ClientView {
            clients: vec![
                ClientPaneView {
                    client_id: a.clone(),
                    pane_id: pane.clone(),
                },
                ClientPaneView {
                    client_id: b.clone(),
                    pane_id: other.clone(),
                },
            ],
            ..ClientView::default()
        };
        let hold = Duration::from_secs(30);
        let deadline = |view: &ClientView| {
            typing::InputSource::ClientClocks {
                clients: &view.clients,
                input_ms: &view.presence.client_input_ms,
            }
            .deadline(&pane, Some(hold))
        };
        let mut deadlines = vec![deadline(&view)];
        view.presence.client_input_ms.insert(b.clone(), 200_000);
        deadlines.push(deadline(&view));
        view.presence.client_input_ms.insert(a, 100_000);
        deadlines.push(deadline(&view));
        view.clients[1].pane_id = pane.clone();
        deadlines.push(deadline(&view));
        assert_eq!(deadlines, [None, None, Some(130_000), Some(230_000)]);
    }

    #[test]
    fn capture_trim_keeps_last_requested_lines() {
        let (raw, lines) = capture_tail("a\nb\nc\nd\n".to_owned(), Some(2));
        assert_eq!(lines, vec!["c", "d"]);
        assert_eq!(raw, "c\nd\n");
    }

    #[test]
    fn capture_tail_leaves_visible_screen_unchanged() {
        let text = "a\r\nb\n \t\n\n";
        let (raw, lines) = capture_tail(text.to_owned(), None);
        assert_eq!(raw, text);
        assert_eq!(lines, ["a", "b", " \t", ""]);
    }

    #[test]
    fn capture_tail_counts_content_before_blank_padding() {
        let (raw, lines) = capture_tail("a\nb\nc\nd\n \t\n\n".to_owned(), Some(2));
        assert_eq!(lines, ["c", "d"]);
        assert_eq!(raw, "c\nd\n");
    }

    #[test]
    fn capture_tail_ignores_sgr_only_padding() {
        let (raw, lines) = capture_tail(
            "\x1b[31ma\n\x1b[31mb\n\x1b[m\n \x1b[0m\t\n".to_owned(),
            Some(1),
        );
        assert_eq!(lines, ["\x1b[31mb"]);
        assert_eq!(raw, "\x1b[31mb\n");
    }

    #[test]
    fn capture_tail_keeps_short_content_and_original_newline() {
        let (raw, lines) = capture_tail("a\nb\n\n".to_owned(), Some(500));
        assert_eq!(lines, ["a", "b"]);
        assert_eq!(raw, "a\nb\n");
        let (raw, lines) = capture_tail("a\nb".to_owned(), Some(500));
        assert_eq!(lines, ["a", "b"]);
        assert_eq!(raw, "a\nb");
    }

    #[test]
    fn command_summary_omits_the_tmux_socket() {
        let summary = args_summary("-S /run/user/1000/rimz/tmux/server list-panes -s -t room");
        assert_eq!(summary, "list-panes room ...");
    }

    #[test]
    fn pane_from_env_value_normalizes_per_mux() {
        assert_eq!(
            pane_from_env_value(MuxName::Zellij, "3"),
            PaneId::from_parts(MuxName::Zellij, "terminal_3"),
        );
        assert_eq!(
            pane_from_env_value(MuxName::Tmux, "%5"),
            PaneId::from_parts(MuxName::Tmux, "%5"),
        );
    }

    #[test]
    fn pane_backend_mismatch_is_rejected_before_running_mux_command() {
        let pane = PaneId::from_parts(MuxName::Zellij, "terminal_1");
        let err = ensure_pane_backend(&pane, MuxName::Tmux).unwrap_err();
        assert!(matches!(
            err,
            MuxErr::PaneBackendMismatch {
                expected: MuxName::Tmux,
                actual: MuxName::Zellij,
                ..
            }
        ));
    }

    #[test]
    fn mux_err_display_summarizes_args_and_stderr() {
        let args = [
            "attach",
            "--create-background",
            "rimz-room",
            "options",
            "--default-mode",
            "locked",
            "--show-startup-tips",
            "false",
        ]
        .join(" ");
        let cases = vec![
            (
                MuxErr::Command {
                    program: "zellij".to_owned(),
                    args: args.clone(),
                    stderr: "one\ntwo\nthree\nfour\nfive\n".to_owned(),
                },
                vec!["zellij attach rimz-room ...", "one\ntwo\nthree\nfour\n..."],
                vec!["--default-mode"],
                Some(args.as_str()),
            ),
            (
                MuxErr::Timeout {
                    program: "zellij".to_owned(),
                    args: "attach --create rimz-room options --default-mode locked".to_owned(),
                    timeout: Duration::from_secs(8),
                },
                vec!["zellij attach rimz-room ..."],
                vec!["--default-mode"],
                None,
            ),
            (
                MuxErr::Command {
                    program: "zellij".to_owned(),
                    args: "action list-panes".to_owned(),
                    stderr: "€".repeat(200),
                },
                vec!["..."],
                Vec::new(),
                None,
            ),
            (
                MuxErr::Command {
                    program: "zellij".to_owned(),
                    args: "--session rimz-room action list-panes --all".to_owned(),
                    stderr: "failed".to_owned(),
                },
                vec!["zellij action list-panes ..."],
                vec!["--session"],
                None,
            ),
        ];

        for (err, expected, absent, stored_args) in cases {
            let rendered = err.to_string();
            for needle in expected {
                assert!(rendered.contains(needle), "{rendered}");
            }
            for needle in absent {
                assert!(!rendered.contains(needle), "{rendered}");
            }
            if let Some(stored_args) = stored_args {
                assert!(matches!(err, MuxErr::Command { args, .. } if args == stored_args));
            }
        }

        let timeouts = [
            (Duration::from_millis(500), "500ms"),
            (Duration::from_millis(1500), "1500ms"),
            (Duration::from_secs(8), "8s"),
            (Duration::from_secs(60), "60s"),
            (Duration::from_nanos(137_482_913), "137ms"),
            (Duration::from_micros(400), "0ms"),
        ];
        let rendered: Vec<_> = timeouts
            .iter()
            .map(|(timeout, _)| {
                MuxErr::Timeout {
                    program: "zellij".to_owned(),
                    args: args.clone(),
                    timeout: *timeout,
                }
                .to_string()
            })
            .collect();
        let expected: Vec<_> = timeouts
            .iter()
            .map(|(_, bound)| {
                format!(
                    "multiplexer command `zellij attach rimz-room ...` did not finish within {bound}; killed"
                )
            })
            .collect();
        assert_eq!(rendered, expected);
        assert!(!rendered[0].contains("0s"), "{}", rendered[0]);
    }

    #[test]
    fn live_session_shares_pid_namespace_verifies_pane_and_server_processes() {
        let ws = crate::ids::WorkspaceId::from_project_root(std::path::Path::new("/tmp/ns-check"));
        let session = "rimz-ns-check";
        let zellij_proc = crate::proc::ProcInfo {
            pid: 500,
            ppid: 1,
            real_uid: 1000,
            cmdline: format!("zellij --server /tmp/zellij-1000/0.41/{session}"),
        };
        let sidebar_proc = crate::proc::ProcInfo {
            pid: 600,
            ppid: 1,
            real_uid: 1000,
            cmdline: format!("rimz sidebar host --workspace {ws} --session {session}"),
        };
        let unrelated = crate::proc::ProcInfo {
            pid: 700,
            ppid: 1,
            real_uid: 1000,
            cmdline: "sleep 60".into(),
        };

        // Non-Linux always allows stamping.
        assert!(live_session_shares_pid_namespace_with(
            false,
            true,
            None,
            &[],
            &[],
            session,
            None,
            &ws,
            Some(1000),
            |_| false,
        ));
        // Inside a RimZ mount view never stamps `host_pid_ns`.
        assert!(!live_session_shares_pid_namespace_with(
            true,
            true,
            Some("4026531836"),
            &[42],
            std::slice::from_ref(&zellij_proc),
            session,
            None,
            &ws,
            Some(1000),
            |_| true,
        ));
        // Pane PID visible in current PID namespace proves same namespace (tmux).
        assert!(live_session_shares_pid_namespace_with(
            true,
            false,
            Some("4026531836"),
            &[42],
            &[],
            session,
            None,
            &ws,
            Some(1000),
            |pid| pid == 42,
        ));
        // Pane PID absent/foreign in `/proc` refuses stamping (private PID ns).
        assert!(!live_session_shares_pid_namespace_with(
            true,
            false,
            Some("4026531836"),
            &[42],
            &[],
            session,
            None,
            &ws,
            Some(1000),
            |_| false,
        ));
        // Zellij (no pane_pids): matching zellij server in current ns proves host.
        assert!(live_session_shares_pid_namespace_with(
            true,
            false,
            Some("4026531836"),
            &[],
            &[unrelated.clone(), zellij_proc],
            session,
            None,
            &ws,
            Some(1000),
            |pid| pid == 500,
        ));
        // Zellij 0.46+: the server's socket is named by the session ID, not the name.
        let id_server = crate::proc::ProcInfo {
            pid: 800,
            ppid: 1,
            real_uid: 1000,
            cmdline: "zellij --server /tmp/zellij-1000/contract_version_1/aa9d9abeffa7".into(),
        };
        for (server_socket_name, proven) in [(Some("aa9d9abeffa7"), true), (None, false)] {
            assert_eq!(
                live_session_shares_pid_namespace_with(
                    true,
                    false,
                    Some("4026531836"),
                    &[],
                    std::slice::from_ref(&id_server),
                    session,
                    server_socket_name,
                    &ws,
                    Some(1000),
                    |pid| pid == 800,
                ),
                proven,
            );
        }
        // Zellij fallback: live room sidebar host in current ns proves host.
        assert!(live_session_shares_pid_namespace_with(
            true,
            false,
            Some("4026531836"),
            &[],
            &[unrelated.clone(), sidebar_proc],
            session,
            None,
            &ws,
            Some(1000),
            |pid| pid == 600,
        ));
        // Private PID ns with no visible server or sidebar refuses stamping.
        assert!(!live_session_shares_pid_namespace_with(
            true,
            false,
            Some("4026531836"),
            &[],
            &[unrelated],
            session,
            None,
            &ws,
            Some(1000),
            |_| true,
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bwrap_private_pid_namespace_cannot_prove_host_session_and_preserves_host_pid_ns() {
        const CHILD_ENV: &str = "RIMZ_TEST_IN_BWRAP_PID_NS";
        if std::env::var_os(CHILD_ENV).is_some() {
            let host_ns = std::env::var("RIMZ_TEST_HOST_NS").expect("host ns");
            let host_pid: u32 = std::env::var("RIMZ_TEST_HOST_PID")
                .expect("host pid")
                .parse()
                .expect("numeric host pid");
            let dir = std::path::PathBuf::from(std::env::var("RIMZ_TEST_DIR").expect("dir"));
            let project = dir.join("project");
            let bin = dir.join("rimz-bin");
            let child_ns = crate::proc::pid_namespace_id().expect("child ns");
            assert_ne!(child_ns, host_ns, "bwrap must run in a distinct PID ns");

            let workspace = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
            let paths = crate::disk::paths::StatePaths::under(workspace.workspace_id.clone(), &dir)
                .unwrap();
            let runtime =
                crate::disk::paths::RuntimePaths::under(workspace.workspace_id.clone(), &dir)
                    .unwrap();
            let shares_ns = live_session_shares_pid_namespace_for_panes(
                &[host_pid],
                &workspace.session_name,
                None,
                &workspace.workspace_id,
            );
            assert!(
                !shares_ns,
                "private PID namespace must not see host pane pid as sharing its namespace"
            );
            let store = crate::store::Store::open(paths.clone(), runtime).unwrap();
            store
                .record_room_bin_with_host_ns(&workspace, bin, "build-bwrap".into(), shares_ns)
                .expect("record room bin");
            let updated = crate::workspace::record::read(&paths.workspace_record).unwrap();
            assert_eq!(
                updated.host_pid_ns.as_deref(),
                Some(host_ns.as_str()),
                "re-recording from a private PID namespace must preserve host_pid_ns"
            );
            return;
        }

        let probe = std::process::Command::new("bwrap")
            .args([
                "--dev-bind",
                "/",
                "/",
                "--unshare-pid",
                "--proc",
                "/proc",
                "/bin/true",
            ])
            .status();
        if !matches!(probe, Ok(status) if status.success()) {
            return;
        }

        let host_ns = crate::proc::pid_namespace_id().expect("host ns");
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let bin = dir.path().join("rimz-bin");
        std::fs::write(&bin, b"rimz").unwrap();
        let workspace = crate::workspace::WorkspaceResolver::resolve(&project, None).unwrap();
        let paths =
            crate::disk::paths::StatePaths::under(workspace.workspace_id.clone(), dir.path())
                .unwrap();
        let runtime =
            crate::disk::paths::RuntimePaths::under(workspace.workspace_id.clone(), dir.path())
                .unwrap();
        let store = crate::store::Store::open(paths.clone(), runtime).unwrap();
        store
            .record_room_bin(&workspace, bin, "build-host".into())
            .unwrap();
        assert_eq!(
            crate::workspace::record::read(&paths.workspace_record)
                .unwrap()
                .host_pid_ns
                .as_deref(),
            Some(host_ns)
        );

        let output = std::process::Command::new("bwrap")
            .args([
                "--dev-bind",
                "/",
                "/",
                "--unshare-pid",
                "--proc",
                "/proc",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "mux::tests::bwrap_private_pid_namespace_cannot_prove_host_session_and_preserves_host_pid_ns",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env("RIMZ_TEST_HOST_NS", host_ns)
            .env("RIMZ_TEST_HOST_PID", std::process::id().to_string())
            .env("RIMZ_TEST_DIR", dir.path())
            .output()
            .expect("run bwrap child test");
        assert!(
            output.status.success(),
            "bwrap child test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let after = crate::workspace::record::read(&paths.workspace_record).unwrap();
        assert_eq!(after.host_pid_ns.as_deref(), Some(host_ns));
        assert_eq!(after.rimz_build.as_deref(), Some("build-bwrap"));
    }
}
