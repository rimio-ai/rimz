use std::collections::BTreeMap;
use std::fmt;

use super::sidebar::{self, SidebarAction, SidebarChord, SidebarKeymap};
use super::{KeyChord, KeyMode, KeyPaletteMode, RoomKeymap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActionFamily {
    CardSlot,
    TerminalTab,
}

impl ActionFamily {
    pub fn label(self) -> &'static str {
        match self {
            Self::CardSlot => "Card 1 to 9",
            Self::TerminalTab => "Terminal tab 1 to 9",
        }
    }

    pub fn runs_label(self) -> &'static str {
        match self {
            Self::CardSlot => "sidebar slot N",
            Self::TerminalTab => "tab terminal N",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionRuns {
    Rimz(&'static [&'static str]),
    PaletteTab(KeyPaletteMode),
    KeysHelp,
    Mode(KeyMode),
    Mux {
        on_sidebar: Option<&'static [&'static str]>,
    },
    Custom(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub order: u16,
    pub family: Option<ActionFamily>,
    pub runs: ActionRuns,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingOrigin {
    Bundled { keymap: &'static str },
    Native,
    User(KeyMode),
    SidebarDefault,
    UserSidebar,
}

impl fmt::Display for BindingOrigin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bundled { keymap } => write!(formatter, "the {keymap} keymap"),
            Self::Native => formatter.write_str("room style native"),
            Self::User(mode) => write!(formatter, "your [keys.bind.{mode}]"),
            Self::SidebarDefault => formatter.write_str("rimz defaults"),
            Self::UserSidebar => formatter.write_str("your [keys.sidebar]"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    pub mode: KeyMode,
    pub chord: KeyChord,
    pub chord_path: Option<Vec<KeyChord>>,
    pub origin: BindingOrigin,
    pub runs: ActionRuns,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarEntry {
    pub id: &'static str,
    pub label: &'static str,
    pub order: u16,
    pub family: Option<ActionFamily>,
    pub palette: Option<KeyPaletteMode>,
    pub sequence: Vec<SidebarChord>,
    pub origin: BindingOrigin,
}

pub const MODE_ORDER: [KeyMode; 6] = [
    KeyMode::Normal,
    KeyMode::Prefix,
    KeyMode::Resize,
    KeyMode::Move,
    KeyMode::Pane,
    KeyMode::Tab,
];

const fn room_action(
    id: &'static str,
    label: &'static str,
    order: u16,
    family: Option<ActionFamily>,
    runs: ActionRuns,
) -> ActionInfo {
    ActionInfo {
        id,
        label,
        order,
        family,
        runs,
    }
}

const MUX: ActionRuns = ActionRuns::Mux { on_sidebar: None };

static ROOM_ACTIONS: &[ActionInfo] = &[
    room_action(
        "palette.cards",
        "Agents palette",
        10,
        None,
        ActionRuns::PaletteTab(KeyPaletteMode::Cards),
    ),
    room_action(
        "palette.commands",
        "Commands palette",
        11,
        None,
        ActionRuns::PaletteTab(KeyPaletteMode::Commands),
    ),
    room_action(
        "palette.new_agent",
        "New agent",
        12,
        None,
        ActionRuns::PaletteTab(KeyPaletteMode::NewAgent),
    ),
    room_action("keys.help", "Keys", 13, None, ActionRuns::KeysHelp),
    room_action(
        "card.next",
        "Next card",
        20,
        None,
        ActionRuns::Rimz(&["sidebar", "walk", "next"]),
    ),
    room_action(
        "card.prev",
        "Previous card",
        21,
        None,
        ActionRuns::Rimz(&["sidebar", "walk", "prev"]),
    ),
    room_action(
        "card.last",
        "Last card",
        22,
        None,
        ActionRuns::Rimz(&["sidebar", "last"]),
    ),
    room_action(
        "card.slot.1",
        "Card 1",
        23,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "1"]),
    ),
    room_action(
        "card.slot.2",
        "Card 2",
        24,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "2"]),
    ),
    room_action(
        "card.slot.3",
        "Card 3",
        25,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "3"]),
    ),
    room_action(
        "card.slot.4",
        "Card 4",
        26,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "4"]),
    ),
    room_action(
        "card.slot.5",
        "Card 5",
        27,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "5"]),
    ),
    room_action(
        "card.slot.6",
        "Card 6",
        28,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "6"]),
    ),
    room_action(
        "card.slot.7",
        "Card 7",
        29,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "7"]),
    ),
    room_action(
        "card.slot.8",
        "Card 8",
        30,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "8"]),
    ),
    room_action(
        "card.slot.9",
        "Card 9",
        31,
        Some(ActionFamily::CardSlot),
        ActionRuns::Rimz(&["sidebar", "slot", "9"]),
    ),
    room_action(
        "worktree.next",
        "Next worktree",
        40,
        None,
        ActionRuns::Rimz(&["sidebar", "walk", "next", "--worktree"]),
    ),
    room_action(
        "worktree.prev",
        "Previous worktree",
        41,
        None,
        ActionRuns::Rimz(&["sidebar", "walk", "prev", "--worktree"]),
    ),
    room_action(
        "filter.needs_you",
        "Needs-you filter",
        50,
        None,
        ActionRuns::Rimz(&["sidebar", "filter", "needs-you", "--toggle"]),
    ),
    room_action(
        "card.close",
        "Close card",
        51,
        None,
        ActionRuns::Rimz(&["sidebar", "close"]),
    ),
    room_action(
        "card.reopen",
        "Reopen closed card",
        52,
        None,
        ActionRuns::Rimz(&["sidebar", "reopen"]),
    ),
    room_action(
        "sidebar.focus",
        "Sidebar focus",
        53,
        None,
        ActionRuns::Rimz(&["sidebar", "focus", "--toggle"]),
    ),
    room_action("pane.focus.left", "Focus pane left", 60, None, MUX),
    room_action("pane.focus.down", "Focus pane down", 61, None, MUX),
    room_action("pane.focus.up", "Focus pane up", 62, None, MUX),
    room_action("pane.focus.right", "Focus pane right", 63, None, MUX),
    room_action("pane.focus.next", "Focus next pane", 64, None, MUX),
    room_action(
        "pane.split.down",
        "Split pane down",
        65,
        None,
        ActionRuns::Mux {
            on_sidebar: Some(&["sidebar", "split", "down"]),
        },
    ),
    room_action(
        "pane.split.right",
        "Split pane right",
        66,
        None,
        ActionRuns::Mux {
            on_sidebar: Some(&["sidebar", "split", "right"]),
        },
    ),
    room_action(
        "pane.zoom",
        "Zoom pane",
        67,
        None,
        ActionRuns::Rimz(&["pane", "zoom"]),
    ),
    room_action("pane.swap.left", "Swap pane left", 68, None, MUX),
    room_action("pane.swap.down", "Swap pane down", 69, None, MUX),
    room_action("pane.swap.up", "Swap pane up", 70, None, MUX),
    room_action("pane.swap.right", "Swap pane right", 71, None, MUX),
    room_action("pane.resize.left", "Resize pane left", 72, None, MUX),
    room_action("pane.resize.down", "Resize pane down", 73, None, MUX),
    room_action("pane.resize.up", "Resize pane up", 74, None, MUX),
    room_action("pane.resize.right", "Resize pane right", 75, None, MUX),
    room_action("pane.close", "Close pane", 76, None, MUX),
    room_action("pane.send_prefix", "Send prefix to pane", 77, None, MUX),
    room_action("tab.new", "New tab", 80, None, MUX),
    room_action(
        "tab.close",
        "Close tab",
        81,
        None,
        ActionRuns::Rimz(&["sidebar", "close", "--tab"]),
    ),
    room_action("tab.prev", "Previous tab", 82, None, MUX),
    room_action("tab.next", "Next tab", 83, None, MUX),
    room_action(
        "tab.dashboard",
        "Dashboard tab",
        84,
        None,
        ActionRuns::Rimz(&["tab", "dashboard"]),
    ),
    room_action(
        "tab.terminal.1",
        "Terminal tab 1",
        85,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "1"]),
    ),
    room_action(
        "tab.terminal.2",
        "Terminal tab 2",
        86,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "2"]),
    ),
    room_action(
        "tab.terminal.3",
        "Terminal tab 3",
        87,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "3"]),
    ),
    room_action(
        "tab.terminal.4",
        "Terminal tab 4",
        88,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "4"]),
    ),
    room_action(
        "tab.terminal.5",
        "Terminal tab 5",
        89,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "5"]),
    ),
    room_action(
        "tab.terminal.6",
        "Terminal tab 6",
        90,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "6"]),
    ),
    room_action(
        "tab.terminal.7",
        "Terminal tab 7",
        91,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "7"]),
    ),
    room_action(
        "tab.terminal.8",
        "Terminal tab 8",
        92,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "8"]),
    ),
    room_action(
        "tab.terminal.9",
        "Terminal tab 9",
        93,
        Some(ActionFamily::TerminalTab),
        ActionRuns::Rimz(&["tab", "terminal", "9"]),
    ),
    room_action(
        "mode.prefix",
        "Prefix mode",
        100,
        None,
        ActionRuns::Mode(KeyMode::Prefix),
    ),
    room_action(
        "mode.resize",
        "Resize mode",
        101,
        None,
        ActionRuns::Mode(KeyMode::Resize),
    ),
    room_action(
        "mode.move",
        "Move mode",
        102,
        None,
        ActionRuns::Mode(KeyMode::Move),
    ),
    room_action(
        "mode.pane",
        "Pane mode",
        103,
        None,
        ActionRuns::Mode(KeyMode::Pane),
    ),
    room_action(
        "mode.tab",
        "Tab mode",
        104,
        None,
        ActionRuns::Mode(KeyMode::Tab),
    ),
    room_action("mode.scrollback", "Scrollback", 105, None, MUX),
    room_action(
        "mode.exit",
        "Exit mode",
        106,
        None,
        ActionRuns::Mode(KeyMode::Normal),
    ),
    room_action("session.detach", "Detach session", 110, None, MUX),
];

struct SidebarActionMeta {
    id: &'static str,
    order: u16,
    family: Option<ActionFamily>,
    palette: Option<KeyPaletteMode>,
}

const fn sidebar_meta(
    id: &'static str,
    order: u16,
    family: Option<ActionFamily>,
    palette: Option<KeyPaletteMode>,
) -> SidebarActionMeta {
    SidebarActionMeta {
        id,
        order,
        family,
        palette,
    }
}

const SIDEBAR_ACTIONS: &[SidebarActionMeta] = &[
    sidebar_meta("move.down", 10, None, None),
    sidebar_meta("move.up", 11, None, None),
    sidebar_meta("move.worktree_down", 12, None, None),
    sidebar_meta("move.worktree_up", 13, None, None),
    sidebar_meta("move.top", 14, None, None),
    sidebar_meta("move.bottom", 15, None, None),
    sidebar_meta("move.screen_top", 16, None, None),
    sidebar_meta("move.screen_middle", 17, None, None),
    sidebar_meta("move.screen_bottom", 18, None, None),
    sidebar_meta("move.half_page_down", 19, None, None),
    sidebar_meta("move.half_page_up", 20, None, None),
    sidebar_meta("move.page_down", 21, None, None),
    sidebar_meta("move.page_up", 22, None, None),
    sidebar_meta("card.focus", 30, None, None),
    sidebar_meta("card.slot.1", 31, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.slot.2", 32, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.slot.3", 33, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.slot.4", 34, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.slot.5", 35, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.slot.6", 36, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.slot.7", 37, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.slot.8", 38, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.slot.9", 39, Some(ActionFamily::CardSlot), None),
    sidebar_meta("card.last", 40, None, None),
    sidebar_meta("card.close", 41, None, None),
    sidebar_meta("read.toggle", 50, None, None),
    sidebar_meta("read.all", 51, None, None),
    sidebar_meta("palette.commands", 60, None, Some(KeyPaletteMode::Commands)),
    sidebar_meta(
        "palette.new_agent",
        61,
        None,
        Some(KeyPaletteMode::NewAgent),
    ),
    sidebar_meta("palette.new_agent_worktree", 62, None, None),
    sidebar_meta("palette.repeat", 63, None, None),
    sidebar_meta("pane.return", 70, None, None),
    sidebar_meta("search.start", 80, None, None),
    sidebar_meta("search.next", 81, None, None),
    sidebar_meta("search.prev", 82, None, None),
    sidebar_meta("filter.asks", 90, None, None),
    sidebar_meta("filter.failures", 91, None, None),
    sidebar_meta("filter.unread", 92, None, None),
    sidebar_meta("filter.working", 93, None, None),
    sidebar_meta("filter.paused", 94, None, None),
    sidebar_meta("filter.done", 95, None, None),
    sidebar_meta("filter.sleeping", 96, None, None),
    sidebar_meta("filter.idle", 97, None, None),
    sidebar_meta("filter.needs_you", 98, None, None),
    sidebar_meta("filter.clear", 99, None, None),
    sidebar_meta("fold.toggle", 110, None, None),
    sidebar_meta("fold.open_all", 111, None, None),
    sidebar_meta("fold.close_all", 112, None, None),
    sidebar_meta("fold.inactive", 113, None, None),
    sidebar_meta("width.narrower", 120, None, None),
    sidebar_meta("width.wider", 121, None, None),
    sidebar_meta("width.reset", 122, None, None),
    sidebar_meta("view.redraw", 130, None, None),
    sidebar_meta("view.reload", 131, None, None),
    sidebar_meta("view.cancel", 132, None, None),
    sidebar_meta("help", 140, None, None),
    sidebar_meta("dashboard.prev", 150, None, None),
    sidebar_meta("dashboard.next", 151, None, None),
];

pub fn actions() -> &'static [ActionInfo] {
    ROOM_ACTIONS
}

pub fn action_info(id: &str) -> Option<&'static ActionInfo> {
    ROOM_ACTIONS.iter().find(|entry| entry.id == id)
}

pub fn mode_entry_path(keymap: &RoomKeymap, mode: KeyMode) -> Option<Vec<KeyChord>> {
    let _ = (keymap, mode);
    None
}

pub fn bindings_by_action(keymap: &RoomKeymap) -> BTreeMap<String, Vec<KeyBinding>> {
    let _ = (keymap.keymap_name, &keymap.user_bindings);
    BTreeMap::new()
}

pub fn bindings_for_argv(keymap: &RoomKeymap, argv: &[&str]) -> Vec<KeyBinding> {
    let _ = (keymap, argv);
    Vec::new()
}

pub fn sidebar_bindings(keymap: &SidebarKeymap) -> Vec<SidebarEntry> {
    let defaults = SidebarKeymap::default();
    let table = sidebar::action_table();
    let mut entries = Vec::new();
    for (sequence, action) in keymap.bindings() {
        let Some(&(id, _, _)) = table.iter().find(|(_, candidate, _)| candidate == action) else {
            continue;
        };
        let Some(meta) = SIDEBAR_ACTIONS.iter().find(|entry| entry.id == id) else {
            continue;
        };
        let is_default = defaults
            .bindings()
            .iter()
            .any(|(default_seq, default_action)| {
                default_seq == sequence && default_action == action
            });
        entries.push(SidebarEntry {
            id,
            label: SidebarAction::label(*action),
            order: meta.order,
            family: meta.family,
            palette: meta.palette,
            sequence: sequence.clone(),
            origin: if is_default {
                BindingOrigin::SidebarDefault
            } else {
                BindingOrigin::UserSidebar
            },
        });
    }
    entries.sort_by_key(|entry| entry.order);
    entries
}

pub fn display_chord_path(path: &[KeyChord]) -> String {
    path.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn display_chord_family(paths: &[&[KeyChord]]) -> Option<String> {
    let _ = paths;
    None
}

pub fn display_sidebar_sequence(sequence: &[SidebarChord]) -> String {
    sequence
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}
