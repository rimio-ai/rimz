pub mod bandwidth;
pub mod keys;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::ids::{AgentKind, AgentSessionId, MuxClientId, PaneId, ViewKind};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientPaneView {
    pub client_id: MuxClientId,
    pub pane_id: PaneId,
}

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

pub const SIDEBAR_CHROME_TITLE: &str = "rimz-sidebar";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneTitleOrigin {
    Team,
    Automation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneTitle {
    text: String,
    lead: Option<(PaneTitleOrigin, usize)>,
}

impl PaneTitle {
    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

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

pub const DASHBOARD_VIEW_NAME: &str = "dashboard";

pub const DAEMONS_VIEW_NAME: &str = "rimzd";

pub fn is_background_view_name(name: &str) -> bool {
    name == DASHBOARD_VIEW_NAME || name == DAEMONS_VIEW_NAME
}

const TERMINAL_VIEW_PREFIX: &str = "term-";

pub(crate) fn terminal_view_name(n: u8) -> String {
    format!("{TERMINAL_VIEW_PREFIX}{n}")
}

pub(crate) fn is_terminal_view_name(name: &str) -> bool {
    name.strip_prefix(TERMINAL_VIEW_PREFIX)
        .is_some_and(|n| matches!(n.as_bytes(), [b'1'..=b'9']))
}

const COMMAND_MARKER: &str = "remote-control";

pub(crate) const APP_SERVER_MARKER: &str = "app-server";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonHost {
    ClaudeRemoteControl,
    Codex,
}

fn command_daemon_host(command: &str) -> Option<DaemonHost> {
    if !command.contains(COMMAND_MARKER) && !command.contains(APP_SERVER_MARKER) {
        return None;
    }
    let argv = crate::proc::command::effective_argv(command);
    let [path, surface, rest @ ..] = argv.words.as_slice() else {
        return None;
    };
    let program = crate::proc::command::basename(path);
    let runs_claude = program == "claude"
        || (argv.from_launcher
            && crate::proc::command::agent_script_path_names_kind(path, "claude"));
    let runs_codex = program == "codex"
        || program.starts_with("codex-")
        || (argv.from_launcher
            && crate::proc::command::agent_script_path_names_kind(path, "codex"));
    match (program, *surface) {
        (_, COMMAND_MARKER) if runs_claude => Some(DaemonHost::ClaudeRemoteControl),
        (_, APP_SERVER_MARKER | COMMAND_MARKER) if runs_codex => Some(DaemonHost::Codex),
        ("rimz", "codex") if rest.first() == Some(&APP_SERVER_MARKER) => Some(DaemonHost::Codex),
        _ => None,
    }
}

pub(crate) fn command_is_host(command: &str) -> bool {
    command_daemon_host(command).is_some()
}

pub(crate) fn command_is_claude_host(command: &str) -> bool {
    command_daemon_host(command) == Some(DaemonHost::ClaudeRemoteControl)
}

pub(crate) fn pane_runs_daemon_host(pane: &PaneRef) -> bool {
    pane.spawn_command.as_deref().is_some_and(command_is_host)
        || pane.command.as_deref().is_some_and(command_is_host)
}

pub(crate) fn pane_is_host(pane: &PaneRef) -> bool {
    pane_runs_daemon_host(pane)
        || pane
            .view_name
            .as_deref()
            .is_some_and(is_background_view_name)
}

pub(crate) fn command_is_sidebar_chrome(command: &str) -> bool {
    command.contains(SIDEBAR_CHROME_TITLE)
        && crate::proc::command::program_label(command) == SIDEBAR_CHROME_TITLE
}

fn skip_cli_flags<'a>(
    tokens: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>,
    allow_host_relay_fd: bool,
) {
    while let Some(&token) = tokens.peek() {
        if matches!(token, "--zellij" | "--tmux")
            || token.starts_with("--mux=")
            || token.starts_with("--root=")
            || token.starts_with("--color=")
            || (allow_host_relay_fd && token.starts_with("--host-relay-fd="))
        {
            tokens.next();
            continue;
        }
        if matches!(token, "--mux" | "--root" | "--color")
            || (allow_host_relay_fd && token == "--host-relay-fd")
        {
            tokens.next();
            tokens.next();
            continue;
        }
        break;
    }
}

fn words_are_launch_chrome<'a>(words: impl IntoIterator<Item = &'a str>) -> bool {
    let mut tokens = words.into_iter().peekable();
    let Some(program) = tokens.next() else {
        return false;
    };
    if crate::proc::command::basename(program) != "rimz" {
        return false;
    }
    skip_cli_flags(&mut tokens, true);
    if tokens.next() != Some("agents") {
        return false;
    }
    skip_cli_flags(&mut tokens, false);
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

pub fn command_is_launch_chrome(command: &str) -> bool {
    let argv = crate::proc::command::effective_argv(command);
    if argv.words.len() > 1 {
        return words_are_launch_chrome(argv.words.iter().copied());
    }
    if let [single] = argv.words.as_slice()
        && single.contains(char::is_whitespace)
    {
        return words_are_launch_chrome(single.split_whitespace());
    }
    words_are_launch_chrome(command.split_whitespace())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeOwnerKind {
    Agent,
    Daemon,
    Script,
}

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

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ElevatedAgent {
    pub kind: AgentKind,
    pub uid: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PaneRef {
    pub pane_id: PaneId,
    pub session_name: String,
    #[serde(default)]
    pub view_id: Option<String>,
    #[serde(default)]
    pub view_kind: Option<ViewKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_floating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground_cmdline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_pid: Option<u32>,
    #[serde(default)]
    pub pane_process_start: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_agent_kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosted_agent_process_start: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_session_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elevated_agent: Option<ElevatedAgent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen_at_ms: Option<u64>,
}

impl PaneRef {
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

    pub fn is_rimz_sidebar(&self) -> bool {
        self.command
            .as_deref()
            .is_some_and(command_is_sidebar_chrome)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SelfCloseVerdict {
    PaneGone,
    Empty { floating_siblings: usize },
    Keep { siblings: usize, reason: String },
}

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
    let working_siblings = siblings
        .iter()
        .filter(|pane| !pane.is_floating && !pane.is_rimz_sidebar())
        .count();
    if working_siblings > 0 {
        return SelfCloseVerdict::Keep {
            siblings: working_siblings,
            reason: "authoritative listing still has working siblings".to_owned(),
        };
    }
    SelfCloseVerdict::Empty {
        floating_siblings: siblings.iter().filter(|pane| pane.is_floating).count(),
    }
}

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
    fn room_mode_declaration_order_matches_sidebar_draw_order() {
        let mut modes = [
            RoomMode::Move,
            RoomMode::Scrollback,
            RoomMode::Resize,
            RoomMode::Tab,
            RoomMode::Pane,
            RoomMode::Prefix,
        ];
        modes.sort();
        assert_eq!(
            modes,
            [
                RoomMode::Prefix,
                RoomMode::Pane,
                RoomMode::Tab,
                RoomMode::Resize,
                RoomMode::Scrollback,
                RoomMode::Move,
            ]
        );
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
    fn launch_chrome_unwraps_wrappers_and_global_flags() {
        let cases = [
            ("FOO=1 rimz agents claude", true),
            ("env FOO=1 /bin/rimz agents claude", true),
            ("sh -c 'rimz agents claude --worktree'", true),
            ("rimz --tmux agents claude", true),
            ("rimz --zellij agents claude", true),
            (
                "rimz --mux zellij --root /repo --color=never agents claude",
                true,
            ),
            ("rimz --host-relay-fd 7 agents claude", true),
            ("rimz --host-relay-fd=7 agents claude", true),
            ("rimz agents --tmux claude", true),
            ("rimz agents --root /repo claude", true),
            ("rimz --mux zellij agents -n 5 logs", true),
            ("rimz --tmux agents logs", false),
            ("rimz agents --tmux logs", false),
            ("rimz agents --root /repo logs", false),
            ("rimz agents --color=never --help", false),
            ("rimz agents --tmux", false),
            ("rimz agents --root /repo", false),
            ("rimz agents --root", false),
            ("env FOO=1 rimz --mux=tmux agents list", false),
            ("rimz --host-relay-fd 7 agents logs", false),
            ("rimz agents claude don't stop", true),
            ("rimz agents logs don't", false),
            ("rimz --tmux agents claude don't stop", true),
            ("rimz --root /Users/o'neil/repo agents claude", true),
            ("rimz --root /Users/o'neil/repo agents logs", false),
            ("rimz agents --root \"/my repo\" logs", false),
            ("sh -c \"rimz agents claude don't stop\"", true),
            ("sh -c \"rimz agents logs don't\"", false),
            ("rimz agents claude trailing\\", true),
            ("rimz agents logs trailing\\", false),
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
        for command in [
            "node /opt/@anthropic-ai/claude-code/cli.js remote-control --spawn worktree",
            "/bin/rimz daemon host --workspace-id w -- \
             node /opt/@anthropic-ai/claude-code/cli.js remote-control --spawn worktree",
            "bun /opt/claude/bin/cli.js remote-control",
        ] {
            assert!(command_is_host(command), "{command}");
            assert!(command_is_claude_host(command), "{command}");
        }
        assert!(pane_runs_daemon_host(&pane(
            "terminal_1",
            "tab_1",
            Some("node /opt/@openai/codex/bin/codex.js app-server")
        )));
        for command in [
            "/bin/rimz agents exec codex --worktree-path /w/codex-app-server-fix \
             --request-file /r/exec.json",
            "/bin/rimz agents exec claude --worktree-path /w/remote-control-fix",
            "codex 'why does the app-server crash'",
            "/bin/sh /tmp/shim/codex 'why does the app-server crash'",
            "node /opt/@openai/codex/bin/codex.js 'why does the app-server crash'",
            "/w/codex/bin/tool app-server",
            "claude 'is claude remote-control on'",
            "node /opt/@anthropic-ai/claude-code/cli.js 'is claude remote-control on'",
            "/w/claude-code/bin/cli.js remote-control",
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

    #[test]
    fn self_close_verdict_ignores_duplicate_tiled_sidebars_and_counts_only_floating() {
        let own = pane("terminal_1", "tab_1", Some(SIDEBAR_CHROME_TITLE));
        let dup_sidebar = pane("terminal_2", "tab_1", Some(SIDEBAR_CHROME_TITLE));
        let floating = PaneRef {
            is_floating: true,
            ..pane("terminal_3", "tab_1", Some("zsh"))
        };
        let worker = pane("terminal_4", "tab_1", Some("codex"));
        let keep_reason = "authoritative listing still has working siblings".to_owned();

        let cases = [
            (
                "duplicate tiled sidebar only",
                vec![own.clone(), dup_sidebar.clone()],
                SelfCloseVerdict::Empty {
                    floating_siblings: 0,
                },
            ),
            (
                "duplicate tiled sidebar plus floating pane",
                vec![own.clone(), dup_sidebar.clone(), floating.clone()],
                SelfCloseVerdict::Empty {
                    floating_siblings: 1,
                },
            ),
            (
                "duplicate tiled sidebar plus working pane",
                vec![own.clone(), dup_sidebar.clone(), worker.clone()],
                SelfCloseVerdict::Keep {
                    siblings: 1,
                    reason: keep_reason.clone(),
                },
            ),
            (
                "duplicate tiled sidebar plus floating and working panes",
                vec![own.clone(), dup_sidebar, floating, worker],
                SelfCloseVerdict::Keep {
                    siblings: 1,
                    reason: keep_reason,
                },
            ),
        ];

        assert_eq!(
            cases
                .iter()
                .map(|(label, panes, _)| (*label, self_close_verdict(panes, &own.pane_id)))
                .collect::<Vec<_>>(),
            cases
                .iter()
                .map(|(label, _, expected)| (*label, expected.clone()))
                .collect::<Vec<_>>(),
        );
    }
}
