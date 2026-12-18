use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{MachineConfig, SidebarConfig, mux::RoomStyle};

pub mod registry;
pub mod sidebar;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct KeysConfig {
    keymap: Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    prefix: Value,
    bind: Value,
    pub(super) sidebar: Value,
}

impl Default for KeysConfig {
    fn default() -> Self {
        Self {
            keymap: Value::String("rimz".into()),
            prefix: Value::Null,
            bind: Value::Object(Default::default()),
            sidebar: Value::Object(Default::default()),
        }
    }
}

impl KeysConfig {
    pub fn keymap(&self) -> &Value {
        &self.keymap
    }

    pub fn set_keymap(&mut self, name: &str) {
        self.keymap = Value::String(name.to_owned());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyChord {
    Character(char),
    Alt(char),
    Ctrl(char),
    Esc,
    Enter,
    Arrow(KeyDirection),
    AltArrow(KeyDirection),
    CtrlArrow(KeyDirection),
}

const ARROW_KEYS: [(&str, KeyDirection); 4] = [
    ("Left", KeyDirection::Left),
    ("Right", KeyDirection::Right),
    ("Up", KeyDirection::Up),
    ("Down", KeyDirection::Down),
];

fn arrow(raw: &str) -> Option<KeyDirection> {
    ARROW_KEYS
        .iter()
        .find(|(name, _)| *name == raw)
        .map(|&(_, direction)| direction)
}

impl KeyChord {
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        match raw {
            "Esc" => return Some(Self::Esc),
            "Enter" => return Some(Self::Enter),
            _ => {}
        }
        if let Some(key) = graphic(raw) {
            return Some(Self::Character(key));
        }
        if let Some(direction) = arrow(raw) {
            return Some(Self::Arrow(direction));
        }
        let (modifier, key) = raw.split_once(['+', '-'])?;
        let modifier = Modifier::parse(modifier)?;
        let key = key.trim();
        if let Some(direction) = arrow(key) {
            return Some(match modifier {
                Modifier::Alt => Self::AltArrow(direction),
                Modifier::Ctrl => Self::CtrlArrow(direction),
            });
        }
        let key = graphic(key)?;
        match modifier {
            Modifier::Alt => Some(Self::Alt(key)),
            Modifier::Ctrl => Some(Self::Ctrl(key.to_ascii_lowercase())),
        }
    }

    fn is_modified(self) -> bool {
        matches!(
            self,
            Self::Alt(_) | Self::Ctrl(_) | Self::AltArrow(_) | Self::CtrlArrow(_)
        )
    }

    pub(crate) fn is_bindable_normal(self) -> bool {
        self.is_modified() && !self.is_terminal_control()
    }

    pub(super) fn parse_prefix(raw: &str) -> Option<Self> {
        Self::parse(raw)
            .filter(|key| matches!(key, Self::Alt(_) | Self::Ctrl(_)) && !key.is_terminal_control())
    }

    fn is_terminal_control(self) -> bool {
        matches!(self, Self::Ctrl(key) if is_terminal_control(key))
    }
}

#[derive(Clone, Copy)]
enum Modifier {
    Alt,
    Ctrl,
}

impl Modifier {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "alt" | "meta" | "m" => Some(Self::Alt),
            "ctrl" | "control" | "c" => Some(Self::Ctrl),
            _ => None,
        }
    }
}

fn is_terminal_control(key: char) -> bool {
    matches!(
        key.to_ascii_lowercase(),
        'h' | 'i' | 'j' | 'm' | '[' | '{' | '?' | '3' | '8'
    )
}

const TERMINAL_CONTROL_REFUSAL: &str =
    "Ctrl aliases for terminal Enter, Esc, Tab, and Backspace cannot be bound here";

fn graphic(raw: &str) -> Option<char> {
    let mut chars = raw.chars();
    let key = chars.next()?;
    (chars.next().is_none() && key.is_ascii_graphic()).then_some(key)
}

impl fmt::Display for KeyChord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Character(key) => write!(formatter, "{key}"),
            Self::Alt(key) => write!(formatter, "Alt+{key}"),
            Self::Ctrl(key) => write!(formatter, "Ctrl+{key}"),
            Self::Esc => formatter.write_str("Esc"),
            Self::Enter => formatter.write_str("Enter"),
            Self::Arrow(direction) => formatter.write_str(arrow_name(*direction)),
            Self::AltArrow(direction) => write!(formatter, "Alt+{}", arrow_name(*direction)),
            Self::CtrlArrow(direction) => write!(formatter, "Ctrl+{}", arrow_name(*direction)),
        }
    }
}

fn arrow_name(direction: KeyDirection) -> &'static str {
    ARROW_KEYS
        .iter()
        .find(|(_, candidate)| *candidate == direction)
        .map_or("?", |(name, _)| name)
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum KeyMode {
    Normal,
    Prefix,
    Pane,
    Tab,
    Resize,
    Move,
}

impl KeyMode {
    const ALL: [Self; 6] = [
        Self::Normal,
        Self::Prefix,
        Self::Pane,
        Self::Tab,
        Self::Resize,
        Self::Move,
    ];

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.to_string() == name)
    }
}

impl fmt::Display for KeyMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Normal => "normal",
            Self::Prefix => "prefix",
            Self::Pane => "pane",
            Self::Tab => "tab",
            Self::Resize => "resize",
            Self::Move => "move",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyDirection {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySplitDirection {
    Right,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPaletteMode {
    Cards,
    Commands,
    NewAgent,
    Keys,
}

impl KeyPaletteMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cards => "cards",
            Self::Commands => "commands",
            Self::NewAgent => "new",
            Self::Keys => "keys",
        }
    }

    pub fn command(self) -> [&'static str; 4] {
        ["palette", "--popup", "--mode", self.as_str()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyActionName {
    PaneFocus(KeyDirection),
    PaneFocusNext,
    PaneSwap(KeyDirection),
    PaneSplit(KeySplitDirection),
    PaneResize(KeyDirection),
    PaneClose,
    PaneSendPrefix,
    CardClose,
    TabClose,
    TabNew,
    TabNext,
    TabPrev,
    Mode(KeyMode),
    Scrollback,
    SessionDetach,
    KeysHelp,
    Command {
        name: &'static str,
        args: &'static [&'static str],
    },
    Palette(KeyPaletteMode),
}

use KeyActionName::{
    CardClose, KeysHelp, Mode, Palette, PaneClose, PaneFocus, PaneFocusNext, PaneResize,
    PaneSendPrefix, PaneSplit, PaneSwap, Scrollback, SessionDetach, TabClose, TabNew, TabNext,
    TabPrev,
};
use KeyDirection::{Down, Left, Right, Up};

const TYPED_ACTIONS: &[(&str, KeyActionName)] = &[
    ("pane.focus.left", PaneFocus(Left)),
    ("pane.focus.right", PaneFocus(Right)),
    ("pane.focus.up", PaneFocus(Up)),
    ("pane.focus.down", PaneFocus(Down)),
    ("pane.focus.next", PaneFocusNext),
    ("pane.swap.left", PaneSwap(Left)),
    ("pane.swap.right", PaneSwap(Right)),
    ("pane.swap.up", PaneSwap(Up)),
    ("pane.swap.down", PaneSwap(Down)),
    ("pane.split.right", PaneSplit(KeySplitDirection::Right)),
    ("pane.split.down", PaneSplit(KeySplitDirection::Down)),
    ("pane.resize.left", PaneResize(Left)),
    ("pane.resize.right", PaneResize(Right)),
    ("pane.resize.up", PaneResize(Up)),
    ("pane.resize.down", PaneResize(Down)),
    ("pane.close", PaneClose),
    ("pane.send_prefix", PaneSendPrefix),
    ("card.close", CardClose),
    ("tab.close", TabClose),
    ("tab.new", TabNew),
    ("tab.next", TabNext),
    ("tab.prev", TabPrev),
    ("mode.prefix", Mode(KeyMode::Prefix)),
    ("mode.pane", Mode(KeyMode::Pane)),
    ("mode.tab", Mode(KeyMode::Tab)),
    ("mode.resize", Mode(KeyMode::Resize)),
    ("mode.move", Mode(KeyMode::Move)),
    ("mode.scrollback", Scrollback),
    ("mode.exit", Mode(KeyMode::Normal)),
    ("session.detach", SessionDetach),
    ("keys.help", KeysHelp),
    ("palette.cards", Palette(KeyPaletteMode::Cards)),
    ("palette.commands", Palette(KeyPaletteMode::Commands)),
    ("palette.new_agent", Palette(KeyPaletteMode::NewAgent)),
];

const RIMZ_COMMANDS: &[(&str, &[&str])] = &[
    ("card.next", &["sidebar", "walk", "next"]),
    ("card.prev", &["sidebar", "walk", "prev"]),
    ("worktree.next", &["sidebar", "walk", "next", "--worktree"]),
    ("worktree.prev", &["sidebar", "walk", "prev", "--worktree"]),
    ("card.slot.1", &["sidebar", "slot", "1"]),
    ("card.slot.2", &["sidebar", "slot", "2"]),
    ("card.slot.3", &["sidebar", "slot", "3"]),
    ("card.slot.4", &["sidebar", "slot", "4"]),
    ("card.slot.5", &["sidebar", "slot", "5"]),
    ("card.slot.6", &["sidebar", "slot", "6"]),
    ("card.slot.7", &["sidebar", "slot", "7"]),
    ("card.slot.8", &["sidebar", "slot", "8"]),
    ("card.slot.9", &["sidebar", "slot", "9"]),
    ("card.last", &["sidebar", "last"]),
    ("tab.dashboard", &["tab", "dashboard"]),
    ("tab.terminal.1", &["tab", "terminal", "1"]),
    ("tab.terminal.2", &["tab", "terminal", "2"]),
    ("tab.terminal.3", &["tab", "terminal", "3"]),
    ("tab.terminal.4", &["tab", "terminal", "4"]),
    ("tab.terminal.5", &["tab", "terminal", "5"]),
    ("tab.terminal.6", &["tab", "terminal", "6"]),
    ("tab.terminal.7", &["tab", "terminal", "7"]),
    ("tab.terminal.8", &["tab", "terminal", "8"]),
    ("tab.terminal.9", &["tab", "terminal", "9"]),
    (
        "filter.needs_you",
        &["sidebar", "filter", "needs-you", "--toggle"],
    ),
    ("card.reopen", &["sidebar", "reopen"]),
    ("sidebar.focus", &["sidebar", "focus", "--toggle"]),
    ("pane.zoom", &["pane", "zoom"]),
];

impl KeyActionName {
    #[cfg(test)]
    pub(crate) fn vocabulary() -> impl Iterator<Item = &'static str> {
        TYPED_ACTIONS
            .iter()
            .map(|(name, _)| *name)
            .chain(RIMZ_COMMANDS.iter().map(|(name, _)| *name))
    }

    pub fn parse(name: &str) -> Option<Self> {
        TYPED_ACTIONS
            .iter()
            .find(|(candidate, _)| *candidate == name)
            .map(|(_, action)| *action)
            .or_else(|| {
                RIMZ_COMMANDS
                    .iter()
                    .find(|(candidate, _)| *candidate == name)
                    .map(|&(name, args)| Self::Command { name, args })
            })
    }

    pub fn changes_mode(self) -> bool {
        matches!(self, Self::Mode(_) | Self::Scrollback)
    }

    pub fn is_motion(self) -> bool {
        match self {
            Self::PaneFocus(_)
            | Self::PaneFocusNext
            | Self::PaneSwap(_)
            | Self::PaneResize(_)
            | Self::TabNext
            | Self::TabPrev => true,
            Self::Command { name, .. } => matches!(
                name,
                "card.next" | "card.prev" | "worktree.next" | "worktree.prev"
            ),
            _ => false,
        }
    }
}

impl fmt::Display for KeyDirection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Up => "up",
            Self::Down => "down",
        })
    }
}

impl fmt::Display for KeyActionName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PaneFocus(direction) => write!(formatter, "pane.focus.{direction}"),
            Self::PaneFocusNext => formatter.write_str("pane.focus.next"),
            Self::PaneSendPrefix => formatter.write_str("pane.send_prefix"),
            Self::PaneSwap(direction) => write!(formatter, "pane.swap.{direction}"),
            Self::PaneResize(direction) => write!(formatter, "pane.resize.{direction}"),
            Self::PaneSplit(KeySplitDirection::Right) => formatter.write_str("pane.split.right"),
            Self::PaneSplit(KeySplitDirection::Down) => formatter.write_str("pane.split.down"),
            Self::PaneClose => formatter.write_str("pane.close"),
            Self::CardClose => formatter.write_str("card.close"),
            Self::TabClose => formatter.write_str("tab.close"),
            Self::TabNew => formatter.write_str("tab.new"),
            Self::TabNext => formatter.write_str("tab.next"),
            Self::TabPrev => formatter.write_str("tab.prev"),
            Self::Mode(KeyMode::Normal) => formatter.write_str("mode.exit"),
            Self::Mode(mode) => write!(formatter, "mode.{mode}"),
            Self::Scrollback => formatter.write_str("mode.scrollback"),
            Self::SessionDetach => formatter.write_str("session.detach"),
            Self::KeysHelp => formatter.write_str("keys.help"),
            Self::Command { name, .. } => formatter.write_str(name),
            Self::Palette(KeyPaletteMode::Cards) => formatter.write_str("palette.cards"),
            Self::Palette(KeyPaletteMode::Commands) => formatter.write_str("palette.commands"),
            Self::Palette(KeyPaletteMode::NewAgent) => formatter.write_str("palette.new_agent"),
            Self::Palette(KeyPaletteMode::Keys) => formatter.write_str("palette.keys"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Named(KeyActionName),
    Run { args: Vec<String> },
}

impl fmt::Display for KeyAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(action) => action.fmt(formatter),
            Self::Run { args } => formatter.write_str(
                &shlex::try_join(std::iter::once("rimz").chain(args.iter().map(String::as_str)))
                    .map_err(|_| fmt::Error)?,
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyNotice {
    pub message: String,
    pub ignored: Option<IgnoredBinding>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoredBinding {
    pub table: BindingTable,
    pub key: String,
    pub reason: IgnoredReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingTable {
    Room(KeyMode),
    Sidebar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoredReason {
    NotAChord,
    NeedsModifier,
    TerminalKey,
    UnknownAction,
    NotAnAction,
    BadRun,
    Duplicate,
    Overlap,
}

type KeyNotices = BTreeMap<String, KeyNotice>;

impl KeyNotice {
    fn setting(message: String) -> Self {
        Self {
            message,
            ignored: None,
        }
    }
}

fn ignore_binding(notices: &mut KeyNotices, binding: IgnoredBinding, why: &str) {
    let setting = match binding.table {
        BindingTable::Room(mode) => format!("keys.bind.{mode}.{:?}", binding.key),
        BindingTable::Sidebar => format!("keys.sidebar.{:?}", binding.key),
    };
    let message = format!("{setting}: {why}; binding ignored");
    notices.insert(
        setting,
        KeyNotice {
            message,
            ignored: Some(binding),
        },
    );
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RoomKeymap {
    pub modes: BTreeMap<KeyMode, BTreeMap<KeyChord, KeyAction>>,
    pub style: Option<RoomKeyStyle>,
    keymap_name: Option<&'static str>,
    user_bindings: BTreeSet<(KeyMode, KeyChord)>,
}

pub(crate) fn room_keymap_label(room_style: RoomStyle, keymap_name: Option<&str>) -> String {
    match room_style {
        RoomStyle::Native => "native style".to_owned(),
        RoomStyle::Rimz => match keymap_name {
            Some(name) if !name.is_empty() => format!("{name} keymap"),
            _ => "rimz style".to_owned(),
        },
    }
}

fn push_len_prefixed_str(bytes: &mut Vec<u8>, value: &str) {
    bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
    bytes.extend_from_slice(value.as_bytes());
}

fn push_direction(bytes: &mut Vec<u8>, direction: KeyDirection) {
    bytes.push(match direction {
        KeyDirection::Left => 0,
        KeyDirection::Right => 1,
        KeyDirection::Up => 2,
        KeyDirection::Down => 3,
    });
}

fn push_chord(bytes: &mut Vec<u8>, chord: KeyChord) {
    match chord {
        KeyChord::Character(key) => {
            bytes.push(0);
            bytes.extend_from_slice(&u32::from(key).to_le_bytes());
        }
        KeyChord::Alt(key) => {
            bytes.push(1);
            bytes.extend_from_slice(&u32::from(key).to_le_bytes());
        }
        KeyChord::Ctrl(key) => {
            bytes.push(2);
            bytes.extend_from_slice(&u32::from(key).to_le_bytes());
        }
        KeyChord::Esc => bytes.push(3),
        KeyChord::Enter => bytes.push(4),
        KeyChord::Arrow(direction) => {
            bytes.push(5);
            push_direction(bytes, direction);
        }
        KeyChord::AltArrow(direction) => {
            bytes.push(6);
            push_direction(bytes, direction);
        }
        KeyChord::CtrlArrow(direction) => {
            bytes.push(7);
            push_direction(bytes, direction);
        }
    }
}

fn push_mode(bytes: &mut Vec<u8>, mode: KeyMode) {
    bytes.push(match mode {
        KeyMode::Normal => 0,
        KeyMode::Prefix => 1,
        KeyMode::Pane => 2,
        KeyMode::Tab => 3,
        KeyMode::Resize => 4,
        KeyMode::Move => 5,
    });
}

fn push_action(bytes: &mut Vec<u8>, action: &KeyAction) {
    match action {
        KeyAction::Named(name) => {
            bytes.push(0);
            push_len_prefixed_str(bytes, &name.to_string());
            if let KeyActionName::Command { args, .. } = name {
                bytes.push(1);
                bytes.extend_from_slice(&(args.len() as u64).to_le_bytes());
                for arg in *args {
                    push_len_prefixed_str(bytes, arg);
                }
            } else {
                bytes.push(0);
            }
        }
        KeyAction::Run { args } => {
            bytes.push(1);
            bytes.extend_from_slice(&(args.len() as u64).to_le_bytes());
            for arg in args {
                push_len_prefixed_str(bytes, arg);
            }
        }
    }
}

impl RoomKeymap {
    pub fn fingerprint(&self) -> String {
        let mut bytes = Vec::from(&b"room-keymap-v1\0"[..]);
        match self.style {
            None => bytes.push(0),
            Some(RoomKeyStyle { prefix, scrollback }) => {
                bytes.push(1);
                push_chord(&mut bytes, prefix);
                bytes.push(match scrollback {
                    KeyScrollback::Vi => 0,
                    KeyScrollback::Native => 1,
                });
            }
        }
        for (&mode, bindings) in &self.modes {
            if bindings.is_empty() {
                continue;
            }
            push_mode(&mut bytes, mode);
            bytes.extend_from_slice(&(bindings.len() as u64).to_le_bytes());
            for (&chord, action) in bindings {
                push_chord(&mut bytes, chord);
                push_action(&mut bytes, action);
            }
        }
        crate::build_id::of_bytes(&bytes)
    }

    pub fn room_style(&self) -> RoomStyle {
        if self.style.is_some() {
            RoomStyle::Rimz
        } else {
            RoomStyle::Native
        }
    }

    pub fn keymap_name(&self) -> Option<&'static str> {
        self.keymap_name
    }

    pub fn label(&self) -> String {
        room_keymap_label(self.room_style(), self.keymap_name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomKeyStyle {
    pub prefix: KeyChord,
    pub scrollback: KeyScrollback,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeyScrollback {
    Vi,
    Native,
}

impl MachineConfig {
    pub fn room_keymap(&self) -> RoomKeymap {
        self.resolve_room_keymap(&mut KeyNotices::new())
    }

    pub fn sidebar_keymap(&self) -> sidebar::SidebarKeymap {
        sidebar::SidebarKeymap::resolve(&self.keys.sidebar, &mut KeyNotices::new())
    }

    pub fn keymaps_with_notices(&self) -> (RoomKeymap, sidebar::SidebarKeymap, KeyNotices) {
        let mut notices = KeyNotices::new();
        let room = self.resolve_room_keymap(&mut notices);
        let sidebar = sidebar::SidebarKeymap::resolve(&self.keys.sidebar, &mut notices);
        (room, sidebar, notices)
    }

    fn resolve_room_keymap(&self, notices: &mut KeyNotices) -> RoomKeymap {
        if self.room.style == RoomStyle::Native {
            let mut normal = BTreeMap::new();
            for (name, key, action) in [
                (
                    "sidebar.focus_key",
                    &self.sidebar.focus_key,
                    "sidebar.focus",
                ),
                ("sidebar.zoom_key", &self.sidebar.zoom_key, "pane.zoom"),
            ] {
                if let Some(chord) = SidebarConfig::key_label(key).and_then(KeyChord::parse) {
                    if chord.is_terminal_control() {
                        notices.insert(
                            name.into(),
                            KeyNotice::setting(format!(
                                "{name}: {TERMINAL_CONTROL_REFUSAL}; binding ignored"
                            )),
                        );
                    } else if chord.is_modified() {
                        normal.insert(
                            chord,
                            KeyAction::Named(
                                KeyActionName::parse(action)
                                    .expect("the command table names both sidebar actions"),
                            ),
                        );
                    }
                }
            }
            return RoomKeymap {
                modes: BTreeMap::from([(KeyMode::Normal, normal)]),
                style: None,
                keymap_name: None,
                user_bindings: BTreeSet::new(),
            };
        }

        let (keymap_name, keymap) = self
            .keys
            .keymap
            .as_str()
            .and_then(bundled_keymap_entry)
            .unwrap_or_else(|| {
                notices.insert(
                    "keys.keymap".into(),
                    KeyNotice::setting(format!(
                        "keys.keymap: expected {}; using the rimz keymap",
                        bundled_keymap_names()
                    )),
                );
                bundled_keymap_entry("rimz").expect("the rimz keymap is bundled")
            });
        let prefix = if self.keys.prefix.is_null() {
            keymap.default_prefix
        } else {
            self.keys
                .prefix
                .as_str()
                .and_then(KeyChord::parse_prefix)
                .unwrap_or_else(|| {
                    notices.insert(
                        "keys.prefix".into(),
                        KeyNotice::setting(format!(
                            "keys.prefix: expected a modified chord such as Alt+p, not a terminal \
                             key alias; using {}",
                            keymap.default_prefix
                        )),
                    );
                    keymap.default_prefix
                })
        };

        let mut map = RoomKeymap {
            modes: BTreeMap::new(),
            style: Some(RoomKeyStyle {
                prefix,
                scrollback: keymap.scrollback,
            }),
            keymap_name: Some(keymap_name),
            user_bindings: BTreeSet::new(),
        };
        for (&mode, bindings) in &keymap.modes {
            let resolved = map.modes.entry(mode).or_default();
            for (key, action) in bindings {
                if key != "<prefix>" {
                    resolved.insert(
                        KeyChord::parse(key).expect("embedded key grammar is pinned by tests"),
                        KeyAction::Named(
                            KeyActionName::parse(action)
                                .expect("embedded actions are pinned by tests"),
                        ),
                    );
                }
            }
        }
        for mode in KeyMode::ALL {
            map.modes.entry(mode).or_default();
        }
        overlay(&mut map, &self.keys.bind, notices);
        for (&mode, bindings) in &keymap.modes {
            if let Some(action) = bindings.get("<prefix>") {
                map.modes.entry(mode).or_default().insert(
                    prefix,
                    KeyAction::Named(
                        KeyActionName::parse(action)
                            .expect("embedded prefix actions are pinned by tests"),
                    ),
                );
                map.user_bindings.remove(&(mode, prefix));
            }
        }
        map
    }
}

#[derive(Deserialize)]
struct BundledKeymap {
    #[serde(deserialize_with = "deserialize_prefix")]
    default_prefix: KeyChord,
    scrollback: KeyScrollback,
    #[serde(flatten)]
    modes: BTreeMap<KeyMode, BTreeMap<String, String>>,
}

fn deserialize_prefix<'de, D: serde::Deserializer<'de>>(raw: D) -> Result<KeyChord, D::Error> {
    let raw = String::deserialize(raw)?;
    KeyChord::parse_prefix(&raw)
        .ok_or_else(|| serde::de::Error::custom(format!("invalid keymap prefix {raw:?}")))
}

const BUNDLED_KEYMAP_FILES: &[(&str, &str)] = &[
    ("rimz", include_str!("../../keymaps/rimz.toml")),
    ("tmux", include_str!("../../keymaps/tmux.toml")),
    ("zellij", include_str!("../../keymaps/zellij.toml")),
    ("vim", include_str!("../../keymaps/vim.toml")),
];

static BUNDLED_KEYMAPS: LazyLock<Vec<(&str, BundledKeymap)>> = LazyLock::new(|| {
    BUNDLED_KEYMAP_FILES
        .iter()
        .map(|&(name, text)| {
            (
                name,
                toml::from_str(text).expect("bundled keymap TOML is pinned by tests"),
            )
        })
        .collect()
});

fn bundled_keymap_entry(name: &str) -> Option<(&'static str, &'static BundledKeymap)> {
    BUNDLED_KEYMAPS
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(name, keymap)| (*name, keymap))
}

pub(super) fn bundled_keymap_list() -> impl Iterator<Item = &'static str> {
    BUNDLED_KEYMAP_FILES.iter().map(|(name, _)| *name)
}

pub(super) fn is_bundled_keymap(name: &str) -> bool {
    BUNDLED_KEYMAP_FILES
        .iter()
        .any(|(candidate, _)| *candidate == name)
}

pub(super) fn bundled_keymap_names() -> String {
    let names: Vec<_> = BUNDLED_KEYMAP_FILES.iter().map(|(name, _)| *name).collect();
    match names.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, [only])) => format!("{only} or {last}"),
        Some((last, rest)) => format!("{}, or {last}", rest.join(", ")),
        None => String::new(),
    }
}

fn overlay(map: &mut RoomKeymap, user: &Value, notices: &mut KeyNotices) {
    let Some(modes) = user.as_object() else {
        notices.insert(
            "keys.bind".into(),
            KeyNotice::setting(
                "keys.bind: expected normal, prefix, pane, tab, resize, or move tables; bindings \
                 ignored"
                    .into(),
            ),
        );
        return;
    };
    for (name, entries) in modes {
        let path = format!("keys.bind.{name}");
        let Some(mode) = KeyMode::parse(name) else {
            notices.insert(
                path.clone(),
                KeyNotice::setting(format!(
                    "{path}: expected normal, prefix, pane, tab, resize, or move; bindings ignored"
                )),
            );
            continue;
        };
        let Some(entries) = entries.as_object() else {
            notices.insert(
                path.clone(),
                KeyNotice::setting(format!(
                    "{path}: expected a table of key bindings; bindings ignored"
                )),
            );
            continue;
        };
        for (key, value) in entries {
            match binding(mode, key, value) {
                Ok((key, Some(action))) => {
                    map.modes.entry(mode).or_default().insert(key, action);
                    map.user_bindings.insert((mode, key));
                }
                Ok((key, None)) => {
                    map.modes.entry(mode).or_default().remove(&key);
                    map.user_bindings.remove(&(mode, key));
                }
                Err((reason, why)) => ignore_binding(
                    notices,
                    IgnoredBinding {
                        table: BindingTable::Room(mode),
                        key: key.clone(),
                        reason,
                    },
                    why,
                ),
            }
        }
    }
}

fn binding(
    mode: KeyMode,
    raw: &str,
    value: &Value,
) -> Result<(KeyChord, Option<KeyAction>), (IgnoredReason, &'static str)> {
    use IgnoredReason::{
        BadRun, NeedsModifier, NotAChord, NotAnAction, TerminalKey, UnknownAction,
    };
    let key = KeyChord::parse(raw).ok_or((
        NotAChord,
        "expected an ASCII key such as x, Alt+x, Ctrl+x, Esc, Enter, or Left",
    ))?;
    if mode == KeyMode::Normal && !key.is_modified() {
        return Err((
            NeedsModifier,
            "normal-mode keys need an Alt or Ctrl modifier, such as Alt+x",
        ));
    }
    if matches!(mode, KeyMode::Normal | KeyMode::Prefix) && key.is_terminal_control() {
        return Err((TerminalKey, TERMINAL_CONTROL_REFUSAL));
    }
    if let Some(name) = value.as_str() {
        return if name == "none" {
            Ok((key, None))
        } else {
            KeyActionName::parse(name)
                .map(|name| (key, Some(KeyAction::Named(name))))
                .ok_or((
                    UnknownAction,
                    "unknown action; use a named action such as card.close, or { run = \"rimz ...\" }",
                ))
        };
    }
    let run = value.as_object().ok_or((
        NotAnAction,
        "expected an action name or { run = \"rimz ...\" }",
    ))?;
    if run.len() != 1 || !run.contains_key("run") {
        return Err((
            BadRun,
            "a command binding accepts only `run`; use { run = \"rimz ...\" }",
        ));
    }
    let run = run["run"]
        .as_str()
        .ok_or((BadRun, "run must be a string starting with `rimz`"))?;
    let mut args = shlex::split(run).ok_or((
        BadRun,
        "run has unmatched quotes; quote each argument as in a shell",
    ))?;
    if args.first().map(String::as_str) != Some("rimz") {
        return Err((
            BadRun,
            "run must start with `rimz`; other programs are not room key actions",
        ));
    }
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err((BadRun, "run arguments must not contain NUL"));
    }
    args.remove(0);
    Ok((key, Some(KeyAction::Run { args })))
}

#[cfg(test)]
mod tests;
