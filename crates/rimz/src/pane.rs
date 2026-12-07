//! Shared pane identity and runtime owner primitives.
//!
//! Pane references are live-view routing metadata shared by agent rollups, mux
//! snapshots, and sidebar projections. They stay outside the
//! store snapshot modules so live-presence types do not depend on durable
//! read/write layers.
//! Coarse daemon-host classification lives here so every projection and mux
//! adapter uses the same pane identity rules.

pub mod bandwidth;
pub mod keys;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use crate::ids::{AgentKind, AgentSessionId, MuxClientId, PaneId, ViewKind};

/// One native observation pairing an attached client with its viewed pane.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientPaneView {
    pub client_id: MuxClientId,
    pub pane_id: PaneId,
}

/// Latest input timestamp (Unix ms) among attached clients viewing this pane.
pub(crate) fn attended_input_ms(
    clients: &[ClientPaneView],
    client_input_ms: &BTreeMap<MuxClientId, u64>,
    pane: &PaneId,
) -> Option<u64> {
    clients
        .iter()
        .filter(|client| client.pane_id == *pane)
        .filter_map(|client| client_input_ms.get(&client.client_id))
        .copied()
        .max()
}

/// Latest input-plus-hold deadline among attached clients viewing this pane.
pub(crate) fn attended_until(
    clients: &[ClientPaneView],
    client_input_ms: &BTreeMap<MuxClientId, u64>,
    pane: &PaneId,
    hold: Duration,
) -> Option<u64> {
    let hold_ms = u64::try_from(hold.as_millis()).unwrap_or(u64::MAX);
    attended_input_ms(clients, client_input_ms, pane).map(|input| input.saturating_add(hold_ms))
}

/// A non-normal room mode; normal is represented by an absent client entry.
/// The declaration order is the order the sidebar draws the modes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomMode {
    Prefix,
    Pane,
    Tab,
    Resize,
    Scrollback,
    Move,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientRoomMode {
    pub client_id: MuxClientId,
    pub mode: RoomMode,
}

impl Ord for ClientPaneView {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.client_id
            .cmp(&other.client_id)
            .then_with(|| self.pane_id.as_str().cmp(other.pane_id.as_str()))
    }
}

impl PartialOrd for ClientPaneView {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Pane title/name and normalized command that mark RimZ's sidebar renderer.
/// The renderer sets the title, and Zellij names the pane at birth. tmux also
/// classifies sidebar spawn argv before the title arrives; both backends
/// publish this command for downstream chrome classifiers.
pub const SIDEBAR_CHROME_TITLE: &str = "rimz-sidebar";

/// The origin that leads an agent pane's display title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneTitleOrigin {
    Team,
    Automation,
}

/// Verbatim pane text with an optional origin lead, never renderer markup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneTitle {
    text: String,
    lead: Option<(PaneTitleOrigin, usize)>,
}

impl PaneTitle {
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The recorded origin, lead, and rest, including the ` · ` separator.
    pub(crate) fn lead(&self) -> Option<(PaneTitleOrigin, &str, &str)> {
        self.lead.map(|(origin, end)| {
            let (lead, rest) = self.text.split_at(end);
            (origin, lead, rest)
        })
    }

    pub(crate) fn with_origin(origin: PaneTitleOrigin, lead: &str, label: &str) -> Self {
        Self {
            text: format!("{lead} · {label}"),
            lead: Some((origin, lead.len())),
        }
    }

    pub(crate) fn push_str(&mut self, suffix: &str) {
        self.text.push_str(suffix);
    }
}

impl From<String> for PaneTitle {
    fn from(text: String) -> Self {
        Self { text, lead: None }
    }
}

impl From<&str> for PaneTitle {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}

impl std::ops::Deref for PaneTitle {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Display for PaneTitle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// View name for the managed dashboard tab (`stats`). Shared by the launcher
/// and pane classifiers so every backend speaks the same name.
pub const DASHBOARD_VIEW_NAME: &str = "dashboard";

/// View name for the managed daemons tab (Codex broker, Claude remote-control
/// host). Shared by the launcher and pane classifiers so every backend speaks
/// the same name.
pub const DAEMONS_VIEW_NAME: &str = "rimzd";

/// Whether `name` is one of RimZ's managed background views (`dashboard` or
/// `rimzd`).
pub fn is_background_view_name(name: &str) -> bool {
    name == DASHBOARD_VIEW_NAME || name == DAEMONS_VIEW_NAME
}

const TERMINAL_VIEW_PREFIX: &str = "term-";

/// View name of numbered terminal `n` (1..=9): the name is its whole identity.
pub(crate) fn terminal_view_name(n: u8) -> String {
    format!("{TERMINAL_VIEW_PREFIX}{n}")
}

/// Whether `name` is a numbered terminal's view name, `term-1` through `term-9`.
pub(crate) fn is_terminal_view_name(name: &str) -> bool {
    name.strip_prefix(TERMINAL_VIEW_PREFIX)
        .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
}

/// Subcommand of the Claude and Codex remote-control hosts.
pub(crate) const COMMAND_MARKER: &str = "remote-control";

/// Subcommand of the Codex app-server daemon and of RimZ's `rimz codex` broker.
pub(crate) const APP_SERVER_MARKER: &str = "app-server";

/// A managed daemon host a command line runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonHost {
    /// `claude remote-control`.
    ClaudeRemoteControl,
    /// The `codex` binary on its `app-server` or `remote-control` surface, or
    /// RimZ's `rimz codex app-server` broker.
    Codex,
}

/// The daemon host a command line runs, read from its program and that program's
/// first argument, through wrappers, JS launchers, and the `rimz daemon host …
/// --` envelope. A launcher script reads as Codex as the agent rule reads it, by a
/// path component naming the kind (`node …/codex/bin/codex.js`). An agent whose
/// prompt or worktree path merely mentions a host surface stays the agent.
fn command_daemon_host(command: &str) -> Option<DaemonHost> {
    let argv = crate::proc::command::effective_argv(command);
    let [path, surface, rest @ ..] = argv.words.as_slice() else {
        return None;
    };
    let program = crate::proc::command::basename(path);
    let runs_codex = program == "codex"
        || program.starts_with("codex-")
        || (argv.from_launcher
            && crate::proc::command::agent_script_path_names_kind(path, "codex"));
    match (program, *surface) {
        ("claude", COMMAND_MARKER) => Some(DaemonHost::ClaudeRemoteControl),
        (_, APP_SERVER_MARKER | COMMAND_MARKER) if runs_codex => Some(DaemonHost::Codex),
        ("rimz", "codex") if rest.first() == Some(&APP_SERVER_MARKER) => Some(DaemonHost::Codex),
        _ => None,
    }
}

/// Whether a command line is one of RimZ's managed daemon hosts.
pub(crate) fn command_is_host(command: &str) -> bool {
    command_daemon_host(command).is_some()
}

pub(crate) fn command_is_claude_host(command: &str) -> bool {
    command_daemon_host(command) == Some(DaemonHost::ClaudeRemoteControl)
}

/// Whether this pane runs one of RimZ's managed daemon hosts.
pub(crate) fn pane_runs_daemon_host(pane: &PaneRef) -> bool {
    pane.spawn_command.as_deref().is_some_and(command_is_host)
        || pane.command.as_deref().is_some_and(command_is_host)
}

/// Whether `pane` belongs to a managed background view (`dashboard` or
/// `rimzd`): view-level classification, not card admission.
pub(crate) fn pane_is_host(pane: &PaneRef) -> bool {
    pane_runs_daemon_host(pane)
        || pane
            .view_name
            .as_deref()
            .is_some_and(is_background_view_name)
}

/// Whether a pane's foreground command is RimZ's own sidebar — chrome to filter
/// from rows, sibling counts, and view classification, never to render. One
/// predicate so the frame's own-view derivation and the daemon-view fold agree.
pub(crate) fn command_is_sidebar_chrome(command: &str) -> bool {
    crate::proc::program_label(command) == SIDEBAR_CHROME_TITLE
}

/// Whether a pane command launches an agent, implicitly or through `launch`.
/// Other agents subcommands, aliases, hidden helpers, and help are not chrome.
/// Zellij scrubs launch argv; tmux keeps the shell row idle until binding.
pub fn command_is_launch_chrome(command: &str) -> bool {
    let mut tokens = command.split_whitespace();
    let Some(program) = tokens.next() else {
        return false;
    };
    let program = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    if program != "rimz" || tokens.next() != Some("agents") {
        return false;
    }
    // An option in this position never precedes a verb: `AgentsArgs` sets
    // `args_conflicts_with_subcommands`, so clap reads the token after an option as the
    // launch spec (`rimz agents -n 5 logs` launches a spec named `logs`). Only the hidden
    // retired `--all`/`--json` are not launch flags, and they refuse before any pane draws.
    let Some(spec_or_command) = tokens.next() else {
        return false;
    };
    !matches!(
        spec_or_command,
        "validate"
            | "explain"
            | "check"
            | "register"
            | "profiles"
            | "list"
            | "ls"
            | "ps"
            | "show"
            | "inspect"
            | "logs"
            | "history"
            | "attribution"
            | "top"
            | "focus"
            | "fork"
            | "molt"
            | "molt-close"
            | "wait"
            | "stop"
            | "restart"
            | "compact"
            | "resume"
            | "refresh"
            | "tune"
            | "mark"
            | "budget"
            | "exec"
            | "host-relay"
            | "session-step"
            | "run-command"
            | "auto-continue"
            | "idle-compact"
            | "ceiling-compact"
            | "idle-stop"
            | "hibernate"
            | "wake"
            | "wake-refault"
            | "cache-keepalive"
            | "auto-redeem"
            | "budget-park"
            | "park-notice"
            | "stall-notice"
            | "stall-nudge"
            | "stall-interrupt"
            | "auto-approve"
            | "run-timeout"
            | "call-timeout"
            | "orphan-subagent"
            | "subagent-digest"
            | "supervise-duty"
            | "refresh-usage"
            | "refresh-context"
            | "help"
            | "-h"
            | "--help"
    )
}

/// Runtime owner class for records that should appear in live views.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeOwnerKind {
    Agent,
    Daemon,
    Script,
}

/// Process identity for read-time runtime projection and straggler lookup.
///
/// Durable records remain on disk after the owner exits. Runtime views hide a
/// row whose owner is proven dead in the observer's PID namespace (keeping
/// unknown and foreign-namespace owners visible). `process_start` is the
/// platform start-time token when available: `ns:<inode>:<ticks>` on Linux when
/// `/proc/self/ns/pid` is readable (bare `<ticks>` otherwise, matched
/// compatibly across reloads), and `start:<secs>` on macOS. It defeats PID
/// reuse and identifies owners from a different Linux PID namespace.
///
/// `ancestors` is the owner process's parents at the instant the owner was
/// built, nearest first, without the owner and without pid 1. It is recorded
/// only from a whole walk over a process whose start token held across it, and
/// is empty otherwise: empty means not known, never "no parents". Both the pane
/// binder and containment-only straggler lookup read it (only when
/// `process_start` belongs to the observer's current PID namespace) to prove or
/// disprove that a pane's root process holds this owner. Ancestor pids carry no
/// start token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeOwner {
    pub kind: RuntimeOwnerKind,
    pub subject_id: String,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_start: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ancestors: Vec<u32>,
}

impl RuntimeOwner {
    /// An owner with no recorded ancestors; reads no process.
    pub fn new(
        kind: RuntimeOwnerKind,
        subject_id: impl Into<String>,
        pid: u32,
        process_start: Option<String>,
    ) -> Self {
        Self {
            kind,
            subject_id: subject_id.into(),
            pid,
            process_start,
            ancestors: Vec::new(),
        }
    }
}

/// A pane-local process hint for an agent CLI running under another real uid.
/// This is display metadata only: it never mutates [`PaneRef::command`], so
/// agent binding and idle synthesis continue to read only mux-reported process
/// identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ElevatedAgent {
    pub kind: AgentKind,
    pub uid: u32,
}

/// Lean pane location for routing humans to the right pane — never used for
/// correctness-critical state.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PaneRef {
    pub pane_id: PaneId,
    pub session_name: String,
    /// The view (tab/window) holding the pane, as an opaque grouping key for
    /// panes in the same listing: on tmux the window's internal id (`@3`), and
    /// on Zellij `tab_{position}`, which shifts when an earlier tab closes.
    /// Never the view's on-screen label, and on Zellij never the stable tab id
    /// a tab action takes: a Zellij tab named "Tab #15" and `tab_15` are
    /// routinely different tabs, and a Zellij tab action must resolve the
    /// stable tab id directly. See docs/internals/multiplexers.md -> Pane and
    /// view IDs.
    #[serde(default)]
    pub view_id: Option<String>,
    #[serde(default)]
    pub view_kind: Option<ViewKind>,
    /// View name as reported by the multiplexer (tmux window name, Zellij tab
    /// name). Advisory UI metadata — used to recognise RimZ-launched background
    /// views such as the remote-control host. Never a correctness signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_name: Option<String>,
    /// The launch name RimZ pinned on the pane, otherwise the multiplexer's
    /// pane title. Advisory naming and classification metadata; agent binding
    /// never reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Whether this pane is a floating overlay rather than part of the tiled
    /// room. Floating panes stay addressable but are not rendered as room rows.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_floating: bool,
    /// Foreground command as reported by the multiplexer, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Full `/proc` cmdline matched to [`Self::command`] when the mux reports
    /// only a program basename. Drives process-row activity and detail; never an identity key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_cmdline: Option<String>,
    /// Birth argv used to launch the pane, if the backend reports it. Advisory
    /// identity/classification metadata, never liveness; display prefers
    /// [`Self::command`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_command: Option<String>,
    /// Current working directory as reported by the multiplexer, if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Best-effort pid of the pane's root process. The pane binder proves a
    /// stamped agent by finding it as the agent's runtime owner or on the
    /// owner's recorded parent chain. On Zellij a raw listing carries the
    /// presence plugin's cached root pid, which can lag a command rerun in
    /// place until the plugin reprobes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_pid: Option<u32>,
    /// Used to detect reused pane IDs across mux restarts.
    #[serde(default)]
    pub pane_process_start: Option<Timestamp>,
    /// Agent kind whose in-pane CLI process is live under this pane's root
    /// process. Producer-derived process-tree truth; process rows use it to
    /// disambiguate shared runtimes, while wired rows use it for binding and
    /// liveness without changing the mux-reported command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_agent_kind: Option<AgentKind>,
    /// Start time of [`Self::hosted_agent_kind`]'s in-pane CLI process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_agent_process_start: Option<Timestamp>,
    /// Session id parsed from a resumed agent command such as
    /// `codex resume <session-id>`. Exact rebirth binding reads this before any
    /// cwd or process-start heuristic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_session_id: Option<AgentSessionId>,
    /// Best-effort marker for an agent descendant running through an elevation
    /// wrapper as another real uid. It stays separate from `command` so the row
    /// can be relabelled without ever binding as a local agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevated_agent: Option<ElevatedAgent>,
    /// Producer wall-clock millisecond when this pane id first appeared in a
    /// repaired frame. `None` means an older producer/cache wrote the frame, so
    /// newborn-specific guards stay disabled for wire compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen_at_ms: Option<u64>,
}

impl PaneRef {
    /// A minimal reference carrying just the normalized pane id — the ambient
    /// stamp hooks and script asks record. Live mux truth (command, cwd,
    /// process start) joins at the pane fold.
    pub fn from_id(pane_id: PaneId) -> Self {
        Self {
            pane_id,
            session_name: String::new(),
            view_id: None,
            view_kind: None,
            view_name: None,
            title: None,
            is_floating: false,
            command: None,
            foreground_cmdline: None,
            spawn_command: None,
            cwd: None,
            pane_pid: None,
            pane_process_start: None,
            hosted_agent_kind: None,
            hosted_agent_process_start: None,
            resumed_session_id: None,
            elevated_agent: None,
            first_seen_at_ms: None,
        }
    }

    /// Whether this pane is RimZ's own sidebar chrome. Worktree liveness checks
    /// ignore it because the sidebar inherits its view's cwd without being a
    /// user pane working in that tree.
    pub fn is_rimz_sidebar(&self) -> bool {
        self.command
            .as_deref()
            .is_some_and(command_is_sidebar_chrome)
    }
}

/// A sidebar's self-close verdict over an authoritative listing: `Empty` once no tiled pane
/// shares its view, with the floating panes there counted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelfCloseVerdict {
    PaneGone,
    Empty { floating_siblings: usize },
    Keep { siblings: usize, reason: String },
}

/// The self-close verdict of the sidebar `own_pane` over `panes`. A stop asks the same
/// question of a tab whose last working pane it closes
/// (`sidebar::produce::hosting::HostingRead::closing_empties_tab`).
pub(crate) fn self_close_verdict(
    panes: &[PaneRef],
    own_pane: &crate::ids::PaneId,
) -> SelfCloseVerdict {
    let Some(own) = panes.iter().find(|pane| &pane.pane_id == own_pane) else {
        return SelfCloseVerdict::PaneGone;
    };
    let Some(view_id) = own.view_id.as_deref() else {
        return SelfCloseVerdict::Keep {
            siblings: 0,
            reason: "own view id is unavailable".to_owned(),
        };
    };
    let siblings = panes
        .iter()
        .filter(|pane| pane.pane_id != *own_pane && pane.view_id.as_deref() == Some(view_id))
        .collect::<Vec<_>>();
    let working_siblings = siblings.iter().filter(|pane| !pane.is_floating).count();
    if working_siblings > 0 {
        return SelfCloseVerdict::Keep {
            siblings: siblings.len(),
            reason: "authoritative listing still has working siblings".to_owned(),
        };
    }
    SelfCloseVerdict::Empty {
        floating_siblings: siblings.len(),
    }
}

/// Pick the session's sidebar pane for a caller: the sidebar sharing the first
/// matching preferred view (in order), else any sidebar in the listing.
pub fn select_sidebar_pane<'a>(
    panes: &'a [PaneRef],
    preferred_views: &[Option<String>],
) -> Option<&'a PaneRef> {
    for view in preferred_views.iter().flatten() {
        if let Some(sidebar) = panes
            .iter()
            .filter(|pane| pane.is_rimz_sidebar())
            .find(|pane| pane.view_id.as_ref() == Some(view))
        {
            return Some(sidebar);
        }
    }
    panes.iter().find(|pane| pane.is_rimz_sidebar())
}

/// The work pane behind `sidebar`, where split, zoom, and return from the
/// sidebar go. The candidates are the panes sharing the sidebar's view (any
/// view when the sidebar has none) that are neither it nor any RimZ sidebar,
/// in listing order: the first that is a `remembered` pane wins, else the
/// first candidate. Each pane is `(id, view, is_sidebar)`; `remembered` is the
/// published frame's per-tab memory, validated against this listing, so a
/// stale or missing frame degrades to the first candidate.
pub fn work_pane_behind<'a>(
    panes: &[(&'a PaneId, Option<&str>, bool)],
    sidebar: &PaneId,
    remembered: &[&PaneId],
) -> Option<&'a PaneId> {
    let sidebar_view = panes
        .iter()
        .find(|(pane, ..)| *pane == sidebar)
        .and_then(|(_, view, _)| *view);
    let mut candidates = panes
        .iter()
        .filter(|(pane, _, is_sidebar)| *pane != sidebar && !is_sidebar)
        .filter(|(_, view, _)| sidebar_view.is_none() || *view == sidebar_view)
        .map(|(pane, ..)| *pane);
    let first = candidates.next()?;
    std::iter::once(first)
        .chain(candidates)
        .find(|pane| remembered.contains(pane))
        .or(Some(first))
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(raw: &str, view: &str, command: Option<&str>) -> PaneRef {
        PaneRef {
            view_id: Some(view.to_owned()),
            command: command.map(ToOwned::to_owned),
            cwd: Some("/repo-worktrees/demo".to_owned()),
            ..PaneRef::from_id(PaneId::from_parts(crate::ids::MuxName::Zellij, raw))
        }
    }

    #[test]
    fn pane_ref_classifies_rimz_sidebar_from_command() {
        assert!(pane("terminal_1", "tab_1", Some(SIDEBAR_CHROME_TITLE)).is_rimz_sidebar());
        assert!(!pane("terminal_1", "tab_1", Some("codex")).is_rimz_sidebar());
        assert!(!pane("terminal_1", "tab_1", Some("zsh")).is_rimz_sidebar());
        assert!(!pane("terminal_1", "tab_1", None).is_rimz_sidebar());
    }

    #[test]
    fn pane_ref_classifies_rimz_sidebar_past_program_paths() {
        assert!(
            pane(
                "terminal_1",
                "tab_1",
                Some("/opt/rimz/rimz-sidebar --serve")
            )
            .is_rimz_sidebar()
        );
        assert!(pane("terminal_1", "tab_1", Some("sudo rimz-sidebar")).is_rimz_sidebar());
        assert!(!pane("terminal_1", "tab_1", Some("rimz")).is_rimz_sidebar());
        assert!(!pane("terminal_1", "tab_1", Some("rimz-sidebar-helper")).is_rimz_sidebar());
    }

    #[test]
    fn launch_chrome_is_agents_launch_not_agents_subcommand() {
        let cases = [
            ("rimz agents claude,codex --worktree=quality-pass", true),
            ("/bin/rimz agents claude --worktree", true),
            ("rimz agents launch plain", true),
            ("rimz agents --new-pane plain", true),
            ("cargo build", false),
            ("rimz agents exec codex", false),
            ("rimz agents wait swift-otter", false),
            ("rimz agents list", false),
            ("rimz agents ls", false),
            ("rimz agents show swift-otter", false),
            ("rimz agents focus swift-otter", false),
            ("rimz agents stop swift-otter", false),
            ("rimz agents logs -f @coder", false),
            ("rimz agents history @coder", false),
            ("rimz agents restart @coder", false),
            ("rimz agents --help", false),
            ("rimz agents -h", false),
        ];
        assert_eq!(
            cases.map(|(command, _)| (command, command_is_launch_chrome(command))),
            cases
        );
    }

    #[test]
    fn pane_ref_classifies_daemon_hosts_across_identity_fields() {
        for view_name in [DASHBOARD_VIEW_NAME, DAEMONS_VIEW_NAME] {
            let agent_pane = PaneRef {
                view_name: Some(view_name.to_owned()),
                ..pane("terminal_1", "tab_1", Some("claude"))
            };
            assert!(pane_is_host(&agent_pane), "{view_name}");
            assert!(!pane_runs_daemon_host(&agent_pane), "{view_name}");
        }
        assert!(pane_is_host(&pane(
            "terminal_1",
            "tab_1",
            Some("claude remote-control --spawn worktree")
        )));
        assert!(pane_is_host(&pane(
            "terminal_1",
            "tab_1",
            Some("rimz codex app-server serve --workspace-id w")
        )));
        assert!(pane_is_host(&PaneRef {
            spawn_command: Some("claude remote-control --spawn worktree".to_owned()),
            ..pane("terminal_1", "tab_1", None)
        }));
        assert!(pane_is_host(&PaneRef {
            spawn_command: Some(
                "/bin/rimz daemon host --workspace-id w -- env \
                 CLAUDE_CONFIG_DIR='/srv/my work' claude remote-control --spawn worktree"
                    .to_owned()
            ),
            ..pane("terminal_1", "tab_1", None)
        }));
        for command in [
            "/home/u/.codex/packages/standalone/current/codex app-server",
            "node /usr/bin/codex remote-control start",
            "/bin/sh /tmp/shim/codex app-server",
            "node /opt/@openai/codex/bin/codex.js app-server",
            "/bin/rimz daemon host --workspace-id w -- \
             node /opt/@openai/codex/bin/codex.js remote-control start",
        ] {
            assert!(command_is_host(command), "{command}");
        }
        // Zellij reports a hand-started daemon's foreground argv in full.
        assert!(pane_runs_daemon_host(&pane(
            "terminal_1",
            "tab_1",
            Some("node /opt/@openai/codex/bin/codex.js app-server")
        )));
        // An agent whose worktree path or prompt merely mentions a host surface
        // is the agent, not the host.
        for command in [
            "/bin/rimz agents exec codex --worktree-path /w/codex-app-server-fix \
             --request-file /r/exec.json",
            "/bin/rimz agents exec claude --worktree-path /w/remote-control-fix",
            "codex 'why does the app-server crash'",
            "/bin/sh /tmp/shim/codex 'why does the app-server crash'",
            "node /opt/@openai/codex/bin/codex.js 'why does the app-server crash'",
            "/w/codex/bin/tool app-server",
            "claude 'is claude remote-control on'",
        ] {
            assert!(!command_is_host(command), "{command}");
            assert!(!pane_runs_daemon_host(&PaneRef {
                spawn_command: Some(command.to_owned()),
                ..pane("terminal_1", "tab_1", Some(command))
            }));
        }
        for view_name in [DASHBOARD_VIEW_NAME, DAEMONS_VIEW_NAME] {
            assert!(
                pane_is_host(&PaneRef {
                    view_name: Some(view_name.to_owned()),
                    ..pane("terminal_1", "tab_1", Some("rimz"))
                }),
                "{view_name}",
            );
        }
        assert!(!pane_is_host(&PaneRef {
            view_name: Some("work".to_owned()),
            ..pane("terminal_1", "tab_1", Some("claude"))
        }));
    }

    #[test]
    fn sidebar_selection_respects_preferred_view_order() {
        let panes = vec![
            pane("terminal_1", "tab_1", Some(SIDEBAR_CHROME_TITLE)),
            pane("terminal_2", "tab_2", Some(SIDEBAR_CHROME_TITLE)),
        ];

        let selected = select_sidebar_pane(
            &panes,
            &[Some("tab_2".to_owned()), Some("tab_1".to_owned())],
        )
        .expect("sidebar");

        assert_eq!(selected.pane_id.as_str(), "zellij:terminal_2");
    }

    #[test]
    fn sidebar_selection_falls_back_to_any_sidebar() {
        let panes = vec![
            pane("terminal_1", "tab_1", Some("zsh")),
            pane("terminal_2", "tab_2", Some(SIDEBAR_CHROME_TITLE)),
        ];

        let selected =
            select_sidebar_pane(&panes, &[Some("missing".to_owned())]).expect("fallback sidebar");

        assert_eq!(selected.pane_id.as_str(), "zellij:terminal_2");
    }

    #[test]
    fn sidebar_selection_ignores_non_sidebar_panes() {
        let panes = vec![
            pane("terminal_1", "tab_1", Some("zsh")),
            pane("terminal_2", "tab_2", Some("codex")),
        ];

        assert!(select_sidebar_pane(&panes, &[Some("tab_1".to_owned())]).is_none());
        assert!(select_sidebar_pane(&[], &[]).is_none());
    }

    #[test]
    fn work_pane_behind_prefers_a_live_remembered_pane_in_the_sidebar_view() {
        let id = |raw: &str| PaneId::from_parts(crate::ids::MuxName::Zellij, raw);
        let (s, a, b, c, t) = (id("s"), id("a"), id("b"), id("c"), id("t"));
        let listing = |b_view: &'static str, b_sidebar: bool| {
            vec![
                (&s, Some("tab_1"), true),
                (&a, Some("tab_1"), false),
                (&t, Some("tab_1"), true),
                (&b, Some(b_view), b_sidebar),
                (&c, Some("tab_2"), false),
            ]
        };
        let panes = listing("tab_1", false);
        assert_eq!(
            work_pane_behind(&panes, &s, &[&b]),
            Some(&b),
            "remembered and live"
        );
        assert_eq!(
            work_pane_behind(&panes, &s, &[&c, &b]),
            Some(&b),
            "another tab's memory"
        );
        assert_eq!(
            work_pane_behind(&panes, &s, &[]),
            Some(&a),
            "nothing remembered"
        );
        assert_eq!(
            work_pane_behind(&panes, &s, &[&t]),
            Some(&a),
            "a second sidebar"
        );
        let closed = id("gone");
        assert_eq!(work_pane_behind(&panes, &s, &[&closed]), Some(&a), "closed");
        assert_eq!(
            work_pane_behind(&listing("tab_2", false), &s, &[&b]),
            Some(&a),
            "moved"
        );
        assert_eq!(
            work_pane_behind(&listing("tab_1", true), &s, &[&b]),
            Some(&a),
            "now a sidebar"
        );
        let alone = [
            (&s, Some("tab_1"), true),
            (&t, Some("tab_1"), true),
            (&c, Some("tab_2"), false),
        ];
        assert_eq!(
            work_pane_behind(&alone, &s, &[&t, &c]),
            None,
            "no candidate"
        );
        let viewless = [(&s, None, true), (&c, Some("tab_2"), false)];
        assert_eq!(work_pane_behind(&viewless, &s, &[]), Some(&c), "any view");
    }
}
