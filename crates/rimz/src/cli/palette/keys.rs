use std::collections::BTreeMap;

use ratatui::crossterm::event::{KeyCode, KeyModifiers};
use rimz::config::MachineConfig;
use rimz::config::keys::registry::{
    self, ActionFamily, ActionRuns, BindingOrigin, KeyBinding, SidebarEntry,
};
use rimz::config::keys::sidebar::{SidebarChord, SidebarKey, SidebarKeymap};
use rimz::config::keys::{
    BindingTable, IgnoredBinding, IgnoredReason, KeyAction, KeyActionName, KeyChord, KeyDirection,
    KeyMode, KeyNotice, KeyPaletteMode, RoomKeymap,
};
use rimz::ids::{MuxName, PaneId};

use super::Mode;
use super::commands::{
    destructive_verb_for_path, effective_run_for_args, strip_room_flags_owned,
    strip_session_name_owned,
};
use super::model::{Action, Effect, Entry, FooterCommand, command_line};
use crate::cli::catalog::{
    Catalog, CatalogEntry, ExclusionClass, LeafClass, RunKind, catalog, classify, try_catalog,
};

pub(super) const PENDING_RELOAD_NOTICE: &str =
    "this room still has the old keys: ↻ reload applies these";
pub(super) const TAKING_KEYS_NOTICE: &str = "↻ this room is taking the new keys…";
pub(super) const NOT_TAKEN_TAIL: &str = " · ↻ reload retries · rimz doctor";
pub(super) const NOT_TAKEN_NOTICE: &str = "this room did not take the new keys";
pub(super) const RESOLVER_MORE_TAIL: &str = " more: rimz keys";

const TMUX_PREFIX_REPLACES: &[(&str, &str)] =
    &[("f", "tmux find-window"), ("w", "tmux choose-tree")];

fn tmux_prefix_replaces(
    mux: MuxName,
    mode: KeyMode,
    chord_display: &str,
    action_id: &str,
) -> Option<&'static str> {
    if mux != MuxName::Tmux || mode != KeyMode::Prefix || action_id != "palette.cards" {
        return None;
    }
    TMUX_PREFIX_REPLACES
        .iter()
        .find_map(|(chord, replaces)| (*chord == chord_display).then_some(*replaces))
}

pub(super) const SESSION_NAME_PATHS: &[&[&str]] = &[
    &["codex", "app-server", "serve"],
    &["palette"],
    &["pane", "detach"],
    &["pane", "focus"],
    &["pane", "list"],
    &["pane", "zoom"],
    &["sidebar", "close"],
    &["sidebar", "filter"],
    &["sidebar", "focus"],
    &["sidebar", "frame"],
    &["sidebar", "host"],
    &["sidebar", "last"],
    &["sidebar", "reopen"],
    &["sidebar", "serve"],
    &["sidebar", "slot"],
    &["sidebar", "snapshot"],
    &["sidebar", "split"],
    &["sidebar", "wake"],
    &["sidebar", "walk"],
    &["tab", "daemons"],
    &["tab", "dashboard"],
    &["tab", "terminal"],
];

#[derive(Clone, Debug)]
pub(super) struct KeysData {
    pub(super) room_keymap: RoomKeymap,
    pub(super) sidebar_keymap: SidebarKeymap,
    pub(super) resolver_notices: Vec<KeyNotice>,
    room_fingerprint: String,
    custom_exclusions: BTreeMap<Vec<String>, Option<ExclusionClass>>,
}

impl KeysData {
    pub(super) fn new(
        room_keymap: RoomKeymap,
        sidebar_keymap: SidebarKeymap,
        resolver_notices: Vec<KeyNotice>,
    ) -> Self {
        let mut custom_exclusions = BTreeMap::new();
        for bindings in room_keymap.modes.values() {
            for action in bindings.values() {
                if let KeyAction::Run { args } = action
                    && !custom_exclusions.contains_key(args)
                {
                    custom_exclusions.insert(args.clone(), classify::exclusion_for_argv(args));
                }
            }
        }
        Self {
            room_fingerprint: room_keymap.fingerprint(),
            room_keymap,
            sidebar_keymap,
            resolver_notices,
            custom_exclusions,
        }
    }

    pub(super) fn from_machine(machine: &MachineConfig) -> Self {
        let (room_keymap, sidebar_keymap, notices) = machine.keymaps_with_notices();
        Self::new(room_keymap, sidebar_keymap, notices.into_values().collect())
    }

    pub(super) fn room_fingerprint(&self) -> &str {
        &self.room_fingerprint
    }

    pub(super) fn is_native(&self) -> bool {
        self.room_keymap.style.is_none()
    }

    pub(super) fn takes_ctrl_g(&self, mux: MuxName) -> bool {
        (self.is_native() && mux == MuxName::Zellij)
            || self
                .room_key(KeyMode::Normal, KeyChord::Ctrl('g'))
                .is_some()
    }

    pub(super) fn room_key(&self, mode: KeyMode, chord: KeyChord) -> Option<RoomKey> {
        let action = self.room_keymap.modes.get(&mode)?.get(&chord)?;
        Some(match action {
            KeyAction::Named(KeyActionName::Palette(palette)) => {
                RoomKey::Tab(palette_mode_to_tab(*palette))
            }
            KeyAction::Named(KeyActionName::KeysHelp) => RoomKey::Tab(Mode::Keys),
            KeyAction::Named(KeyActionName::Mode(KeyMode::Prefix)) => RoomKey::Prefix,
            _ => RoomKey::Elsewhere,
        })
    }

    pub(super) fn prefix_hint(&self, prefix: KeyChord) -> PrefixHint {
        let bindings = self.room_keymap.modes.get(&KeyMode::Prefix);
        let tab_keys = [Mode::Cards, Mode::New, Mode::Commands, Mode::Keys]
            .into_iter()
            .filter_map(|tab| {
                bindings?
                    .keys()
                    .copied()
                    .filter(|&chord| {
                        self.room_key(KeyMode::Prefix, chord) == Some(RoomKey::Tab(tab))
                    })
                    .max_by_key(|&chord| (matches!(chord, KeyChord::Character(_)), chord))
                    .map(|chord| (chord, mode_tab_name(tab)))
            })
            .collect();
        PrefixHint { prefix, tab_keys }
    }

    fn custom_exclusion(&self, argv: &[String]) -> Option<ExclusionClass> {
        self.custom_exclusions.get(argv).copied().flatten()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum KeyGroup {
    PendingReload,
    Mode {
        mode: KeyMode,
        entry_note: Option<String>,
    },
    Sidebar,
    Settings,
}

impl KeyGroup {
    pub(super) fn header_label(&self) -> Option<&'static str> {
        match self {
            Self::PendingReload => None,
            Self::Mode { mode, .. } => Some(mode_heading(*mode)),
            Self::Sidebar => Some("IN THE SIDEBAR"),
            Self::Settings => Some("SETTINGS"),
        }
    }

    pub(super) fn header_right(&self) -> Option<&str> {
        match self {
            Self::Mode { entry_note, .. } => entry_note.as_deref(),
            Self::PendingReload | Self::Sidebar | Self::Settings => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum KeyRowKind {
    ReloadRow,
    NativeRoomStyle,
    RimzCommand { argv: Vec<String> },
    PaletteTab { mode: Mode, seed_worktree: bool },
    KeysHelp,
    MuxAction,
    ModeSwitch(KeyMode),
    SidebarAction,
    CustomRun { argv: Vec<String> },
    CustomExcluded(ExclusionClass),
    Family { is_sidebar: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct KeyRowData {
    pub(super) group: KeyGroup,
    pub(super) kind: KeyRowKind,
    pub(super) chord_display: String,
    pub(super) full_chord_display: Option<String>,
    pub(super) mode_label: String,
    pub(super) action_id: String,
    pub(super) label: String,
    pub(super) runs_col: String,
    pub(super) runs_faint: bool,
    pub(super) details_runs: String,
    pub(super) details_sidebar: Option<String>,
    pub(super) details_replaces: Option<&'static str>,
    pub(super) also: Vec<String>,
    pub(super) origin: String,
    pub(super) strip_note: Option<String>,
    pub(super) chord_match_indices: Vec<usize>,
    pub(super) label_match_indices: Vec<usize>,
    pub(super) runs_match_indices: Vec<usize>,
}

impl KeyRowData {
    pub(super) fn footer_command(&self, session: &str, opener: Option<&PaneId>) -> FooterCommand {
        match &self.kind {
            KeyRowKind::ReloadRow => FooterCommand {
                text: "$ rimz reload".to_owned(),
                prompt: None,
                muted_suffix: None,
                enabled: true,
            },
            KeyRowKind::NativeRoomStyle => FooterCommand {
                text: "$ rimz config set room.style ‹style›".to_owned(),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            },
            KeyRowKind::RimzCommand { argv } | KeyRowKind::CustomRun { argv } => {
                let args = key_rimz_args_with_session(argv, session, opener);
                FooterCommand {
                    text: format!("$ {}", command_line(&args)),
                    prompt: None,
                    muted_suffix: None,
                    enabled: true,
                }
            }
            KeyRowKind::PaletteTab { mode, .. } => FooterCommand {
                text: format!("opens the {} tab", mode_tab_name(*mode)),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            },
            KeyRowKind::KeysHelp => FooterCommand {
                text: "you are here".to_owned(),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            },
            KeyRowKind::MuxAction | KeyRowKind::ModeSwitch(_) | KeyRowKind::CustomExcluded(_) => {
                let text = match self.full_chord_display.as_deref() {
                    Some(chord) => format!("press {chord} in your pane"),
                    None => format!("no key enters {}", self.mode_label),
                };
                FooterCommand {
                    text,
                    prompt: None,
                    muted_suffix: None,
                    enabled: false,
                }
            }
            KeyRowKind::SidebarAction => FooterCommand {
                text: format!("press {} in the sidebar", self.chord_display),
                prompt: None,
                muted_suffix: None,
                enabled: false,
            },
            KeyRowKind::Family { is_sidebar } => {
                let text = if *is_sidebar {
                    format!("press {} in the sidebar", self.chord_display)
                } else {
                    match self.full_chord_display.as_deref() {
                        Some(chord) => format!("press {chord} in your pane"),
                        None => format!("no key enters {}", self.mode_label),
                    }
                };
                FooterCommand {
                    text,
                    prompt: None,
                    muted_suffix: None,
                    enabled: false,
                }
            }
        }
    }

    pub(super) fn strip_text(&self) -> String {
        if matches!(self.kind, KeyRowKind::ReloadRow) {
            return "rebinds open rooms now".to_owned();
        }
        if matches!(self.kind, KeyRowKind::NativeRoomStyle) {
            return "choose rimz to bind the full room keymap".to_owned();
        }
        if let KeyRowKind::CustomExcluded(class) = self.kind {
            return format!(
                "{} · {} · {}",
                self.action_id,
                self.mode_label,
                class.strip_label()
            );
        }
        if !self.also.is_empty() {
            return format!("{} · also {}", self.action_id, self.also.join(", "));
        }
        if let Some(note) = self.strip_note.as_deref() {
            return format!("{} · {note}", self.action_id);
        }
        format!("{} · {}", self.action_id, self.mode_label)
    }
}

fn command_path_accepts_session_name(stripped: &[String]) -> bool {
    SESSION_NAME_PATHS.iter().any(|path| {
        stripped.len() >= path.len()
            && path
                .iter()
                .zip(stripped.iter())
                .all(|(segment, arg)| *segment == arg.as_str())
    })
}

fn has_pane_or_from_pane_flag(args: &[String]) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if matches!(arg.as_str(), "--from-pane" | "--pane")
            || arg.starts_with("--from-pane=")
            || arg.starts_with("--pane=")
        {
            return true;
        }
    }
    false
}

fn insert_flag_pair_before_dd(args: &mut Vec<String>, flag: &str, value: String) {
    if let Some(dd_pos) = args.iter().position(|arg| arg == "--") {
        args.insert(dd_pos, value);
        args.insert(dd_pos, flag.to_owned());
    } else {
        args.push(flag.to_owned());
        args.push(value);
    }
}

pub(super) fn key_rimz_args_with_session(
    argv: &[String],
    session: &str,
    opener: Option<&PaneId>,
) -> Vec<String> {
    let stripped = strip_room_flags_owned(argv);
    let accepts_session = command_path_accepts_session_name(&stripped) && !session.is_empty();
    let mut args = if accepts_session {
        strip_session_name_owned(argv)
    } else {
        argv.to_vec()
    };
    let is_sidebar_close =
        stripped.len() >= 2 && stripped[0] == "sidebar" && stripped[1] == "close";
    if is_sidebar_close
        && let Some(pane) = opener
        && !has_pane_or_from_pane_flag(&args)
    {
        insert_flag_pair_before_dd(&mut args, "--from-pane", pane.to_string());
    }
    if accepts_session {
        insert_flag_pair_before_dd(&mut args, "--session-name", session.to_owned());
    }
    args
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeyArgvClass {
    pub(super) run: RunKind,
    pub(super) danger: bool,
    last_segment: Option<&'static str>,
}

impl KeyArgvClass {
    pub(super) fn destructive_verb(self) -> String {
        match self.last_segment {
            Some(segment) => destructive_verb_for_path(&[segment]),
            None => "run".to_owned(),
        }
    }
}

fn lookup_key_argv_in_catalog(
    cat: &'static Catalog,
    stripped: &[String],
) -> Option<&'static CatalogEntry> {
    (1..=stripped.len().min(3))
        .rev()
        .find_map(|len| cat.lookup(&stripped[..len]))
}

pub(super) fn classify_stripped_key_argv(
    stripped: &[String],
    load_catalog: bool,
) -> Option<KeyArgvClass> {
    let cat = if load_catalog {
        Some(catalog())
    } else {
        try_catalog()
    };
    if let Some(cat) = cat {
        let entry = lookup_key_argv_in_catalog(cat, stripped)?;
        let run = effective_run_for_args(entry, stripped);
        return Some(KeyArgvClass {
            run,
            danger: entry.danger,
            last_segment: entry.path.last().map(String::as_str),
        });
    }
    let path = classify::match_known_path(stripped)?;
    let LeafClass::Admitted {
        run,
        flag_overrides,
        danger,
    } = classify::classify(path)?
    else {
        return None;
    };
    let effective =
        classify::effective_run_for_long_flags(run, flag_overrides, &stripped[path.len()..]);
    Some(KeyArgvClass {
        run: effective,
        danger,
        last_segment: path.last().copied(),
    })
}

pub(super) fn classify_key_argv(argv: &[String], load_catalog: bool) -> Option<KeyArgvClass> {
    let stripped = strip_room_flags_owned(argv);
    classify_stripped_key_argv(&stripped, load_catalog)
}

fn ignored_binding_text(binding: &IgnoredBinding) -> String {
    let table = match binding.table {
        BindingTable::Room(mode) => mode.to_string(),
        BindingTable::Sidebar => "sidebar".to_owned(),
    };
    let reason = match binding.reason {
        IgnoredReason::NotAChord => "not a chord",
        IgnoredReason::NeedsModifier => "needs Alt or Ctrl",
        IgnoredReason::TerminalKey => "a terminal key alias",
        IgnoredReason::UnknownAction => "unknown action",
        IgnoredReason::NotAnAction => "not an action",
        IgnoredReason::BadRun => "bad run command",
        IgnoredReason::Duplicate => "duplicate spelling",
        IgnoredReason::Overlap => "overlaps a bound sequence",
    };
    format!("{} ({table}): {reason}", binding.key)
}

pub(super) fn format_resolver_notice(notices: &[KeyNotice]) -> Option<String> {
    let first = notices.first()?;
    let first = first
        .ignored
        .as_ref()
        .map_or_else(|| first.message.clone(), ignored_binding_text);
    match notices.len() - 1 {
        0 => Some(first),
        extra => Some(format!("{first} · +{extra}{RESOLVER_MORE_TAIL}")),
    }
}

pub(super) fn native_style_note_lines(mux: MuxName) -> [&'static str; 2] {
    match mux {
        MuxName::Tmux => [
            "room style native: RimZ binds only these two;",
            "every other key is your tmux config's own.",
        ],
        MuxName::Zellij => [
            "room style native: RimZ binds only these two;",
            "every other key is your zellij config's own.",
        ],
    }
}

fn mode_heading(mode: KeyMode) -> &'static str {
    match mode {
        KeyMode::Normal => "NORMAL",
        KeyMode::Prefix => "PREFIX",
        KeyMode::Resize => "RESIZE",
        KeyMode::Move => "MOVE",
        KeyMode::Pane => "PANE",
        KeyMode::Tab => "TAB",
    }
}

fn mode_name(mode: KeyMode) -> &'static str {
    match mode {
        KeyMode::Normal => "normal",
        KeyMode::Prefix => "prefix",
        KeyMode::Resize => "resize",
        KeyMode::Move => "move",
        KeyMode::Pane => "pane",
        KeyMode::Tab => "tab",
    }
}

fn mode_tab_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Cards => "Agents",
        Mode::New => "New",
        Mode::Commands => "Commands",
        Mode::Keys => "Keys",
    }
}

pub(super) struct PrefixHint {
    pub(super) prefix: KeyChord,
    pub(super) tab_keys: Vec<(KeyChord, &'static str)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RoomKey {
    Tab(Mode),
    Prefix,
    Elsewhere,
}

pub(super) fn key_chord(code: KeyCode, modifiers: KeyModifiers) -> Option<KeyChord> {
    let alt = modifiers.contains(KeyModifiers::ALT);
    let ctrl = modifiers.contains(KeyModifiers::CONTROL);
    let direction = match code {
        KeyCode::Char(key) if key.is_ascii_graphic() => {
            return match (alt, ctrl) {
                (false, false) => Some(KeyChord::Character(key)),
                (true, false) => Some(KeyChord::Alt(key)),
                (false, true) => Some(KeyChord::Ctrl(key)),
                (true, true) => None,
            };
        }
        KeyCode::Esc if !alt && !ctrl => return Some(KeyChord::Esc),
        KeyCode::Enter if !alt && !ctrl => return Some(KeyChord::Enter),
        KeyCode::Left => KeyDirection::Left,
        KeyCode::Right => KeyDirection::Right,
        KeyCode::Up => KeyDirection::Up,
        KeyCode::Down => KeyDirection::Down,
        _ => return None,
    };
    match (alt, ctrl) {
        (false, false) => Some(KeyChord::Arrow(direction)),
        (true, false) => Some(KeyChord::AltArrow(direction)),
        (false, true) => Some(KeyChord::CtrlArrow(direction)),
        (true, true) => None,
    }
}

fn palette_mode_to_tab(mode: KeyPaletteMode) -> Mode {
    match mode {
        KeyPaletteMode::Cards => Mode::Cards,
        KeyPaletteMode::Commands => Mode::Commands,
        KeyPaletteMode::NewAgent => Mode::New,
        KeyPaletteMode::Keys => Mode::Keys,
    }
}

fn mux_action_details(action_id: &str, mux: MuxName) -> String {
    let mux_name = mux.as_str();
    let noun = match action_id {
        "pane.split.down" | "pane.split.right" => "split",
        "pane.focus.left" | "pane.focus.down" | "pane.focus.up" | "pane.focus.right"
        | "pane.focus.next" => "pane focus",
        "pane.swap.left" | "pane.swap.down" | "pane.swap.up" | "pane.swap.right" => "pane swap",
        "pane.resize.left" | "pane.resize.down" | "pane.resize.up" | "pane.resize.right" => {
            "pane resize"
        }
        "pane.close" => "close pane",
        "pane.send_prefix" => "prefix send",
        "tab.new" => "new tab",
        "tab.prev" => "previous tab",
        "tab.next" => "next tab",
        "mode.scrollback" => "scrollback",
        "session.detach" => "detach",
        _ => "action",
    };
    format!("{mux_name}'s own {noun}, in the pane you press it in")
}

fn paired_sidebar_id(room_action_id: &str) -> Option<&'static str> {
    match room_action_id {
        "card.next" => Some("move.down"),
        "card.prev" => Some("move.up"),
        "worktree.next" => Some("move.worktree_down"),
        "worktree.prev" => Some("move.worktree_up"),
        "card.last" => Some("card.last"),
        "card.close" => Some("card.close"),
        "filter.needs_you" => Some("filter.needs_you"),
        "palette.commands" => Some("palette.commands"),
        "palette.new_agent" => Some("palette.new_agent"),
        _ => None,
    }
}

fn paired_room_id(sidebar_action_id: &str) -> Option<&'static str> {
    match sidebar_action_id {
        "move.down" => Some("card.next"),
        "move.up" => Some("card.prev"),
        "move.worktree_down" => Some("worktree.next"),
        "move.worktree_up" => Some("worktree.prev"),
        "card.last" => Some("card.last"),
        "card.close" => Some("card.close"),
        "filter.needs_you" => Some("filter.needs_you"),
        "palette.commands" => Some("palette.commands"),
        "palette.new_agent" => Some("palette.new_agent"),
        _ => None,
    }
}

fn family_action_id(family: ActionFamily) -> &'static str {
    match family {
        ActionFamily::CardSlot => "card.slot.1..9",
        ActionFamily::TerminalTab => "tab.terminal.1..9",
    }
}

fn binding_full_chord(binding: &KeyBinding) -> Option<String> {
    if binding.mode == KeyMode::Normal {
        Some(registry::display_chord_path(&[binding.chord]))
    } else {
        binding
            .chord_path
            .as_deref()
            .map(registry::display_chord_path)
    }
}

fn collect_room_also(
    action_id: &str,
    self_mode: KeyMode,
    self_chord: KeyChord,
    by_action: &BTreeMap<String, Vec<KeyBinding>>,
    sidebar_entries: &[SidebarEntry],
) -> Vec<String> {
    let mut also = Vec::new();
    if let Some(bindings) = by_action.get(action_id) {
        for binding in bindings {
            if binding.mode == self_mode && binding.chord == self_chord {
                continue;
            }
            let Some(label) = binding_full_chord(binding) else {
                continue;
            };
            if !label.is_empty() && !also.contains(&label) {
                also.push(label);
            }
        }
    }
    if let Some(sb_id) = paired_sidebar_id(action_id) {
        for entry in sidebar_entries.iter().filter(|entry| entry.id == sb_id) {
            let seq = registry::display_sidebar_sequence(&entry.sequence);
            let label = format!("{seq} in the sidebar");
            if !also.contains(&label) {
                also.push(label);
            }
        }
    }
    also
}

fn collect_sidebar_also(
    sidebar_id: &str,
    self_seq: &[SidebarChord],
    by_action: &BTreeMap<String, Vec<KeyBinding>>,
    sidebar_entries: &[SidebarEntry],
) -> Vec<String> {
    let mut also = Vec::new();
    if let Some(room_id) = paired_room_id(sidebar_id)
        && let Some(bindings) = by_action.get(room_id)
    {
        for binding in bindings {
            let Some(label) = binding_full_chord(binding) else {
                continue;
            };
            if !label.is_empty() && !also.contains(&label) {
                also.push(label);
            }
        }
    }
    for entry in sidebar_entries
        .iter()
        .filter(|entry| entry.id == sidebar_id && entry.sequence != self_seq)
    {
        let seq = registry::display_sidebar_sequence(&entry.sequence);
        let label = format!("{seq} in the sidebar");
        if !also.contains(&label) {
            also.push(label);
        }
    }
    also
}

fn collect_sidebar_slot_family_also(by_action: &BTreeMap<String, Vec<KeyBinding>>) -> Vec<String> {
    let mut by_mode: BTreeMap<KeyMode, Vec<(u8, Vec<KeyChord>)>> = BTreeMap::new();
    for slot in 1u8..=9 {
        let action_id = format!("card.slot.{slot}");
        let Some(bindings) = by_action.get(&action_id) else {
            continue;
        };
        for binding in bindings {
            let path = if binding.mode == KeyMode::Normal {
                vec![binding.chord]
            } else if let Some(path) = binding.chord_path.as_deref() {
                path.to_vec()
            } else {
                continue;
            };
            by_mode.entry(binding.mode).or_default().push((slot, path));
        }
    }
    let mut also = Vec::new();
    for mode in registry::MODE_ORDER {
        let Some(mut members) = by_mode.remove(&mode) else {
            continue;
        };
        members.sort_by_key(|(slot, _)| *slot);
        let all_nine = members.len() == 9
            && members
                .iter()
                .enumerate()
                .all(|(idx, (slot, _))| usize::from(*slot) == idx + 1);
        if all_nine {
            let refs: Vec<&[KeyChord]> = members.iter().map(|(_, p)| p.as_slice()).collect();
            if let Some(label) = registry::display_chord_family(&refs) {
                if !also.contains(&label) {
                    also.push(label);
                }
                continue;
            }
        }
        for (_, path) in members {
            let label = registry::display_chord_path(&path);
            if !label.is_empty() && !also.contains(&label) {
                also.push(label);
            }
        }
    }
    also
}

struct PendingRoomRow {
    order: u16,
    chord_sort: String,
    row: KeyRowData,
}

fn build_room_mode_rows(
    mode: KeyMode,
    data: &KeysData,
    mux: MuxName,
    by_action: &BTreeMap<String, Vec<KeyBinding>>,
    sidebar_entries: &[SidebarEntry],
    filtered: bool,
) -> Vec<KeyRowData> {
    let Some(mode_bindings) = data.room_keymap.modes.get(&mode) else {
        return Vec::new();
    };
    if mode_bindings.is_empty() {
        return Vec::new();
    }
    let entry_path = registry::mode_entry_path(&data.room_keymap, mode);
    let entry_note = match mode {
        KeyMode::Normal => {
            (!data.is_native() && !filtered).then(|| "anywhere in the room".to_owned())
        }
        _ => match entry_path.as_deref() {
            Some(path) if !path.is_empty() => {
                Some(format!("{}, then", registry::display_chord_path(path)))
            }
            _ => Some("no key enters it".to_owned()),
        },
    };
    let group = KeyGroup::Mode { mode, entry_note };
    let mode_label = format!("{} mode", mode_name(mode));

    let mut family_members: BTreeMap<ActionFamily, Vec<(u8, String, KeyBinding)>> = BTreeMap::new();
    let mut non_family: Vec<(String, KeyBinding)> = Vec::new();

    for (action_id, bindings) in by_action {
        let info = registry::action_info(action_id);
        for binding in bindings.iter().filter(|b| b.mode == mode) {
            if let Some(info) = info
                && let Some(family) = info.family
                && let Some(slot_digit) = action_id
                    .rsplit('.')
                    .next()
                    .and_then(|s| s.parse::<u8>().ok())
            {
                family_members.entry(family).or_default().push((
                    slot_digit,
                    action_id.clone(),
                    binding.clone(),
                ));
            } else {
                non_family.push((action_id.clone(), binding.clone()));
            }
        }
    }

    let mut items: Vec<PendingRoomRow> = Vec::new();

    for (family, mut members) in family_members {
        members.sort_by_key(|(digit, _, _)| *digit);
        let all_nine = members.len() == 9
            && members
                .iter()
                .enumerate()
                .all(|(idx, (digit, _, _))| usize::from(*digit) == idx + 1);
        let local_paths: Vec<[KeyChord; 1]> = members.iter().map(|(_, _, b)| [b.chord]).collect();
        let local_refs: Vec<&[KeyChord]> = local_paths.iter().map(|p| p.as_slice()).collect();
        let full_paths: Option<Vec<Vec<KeyChord>>> = members
            .iter()
            .map(|(_, _, b)| {
                if b.mode == KeyMode::Normal {
                    Some(vec![b.chord])
                } else {
                    b.chord_path.clone()
                }
            })
            .collect();

        if all_nine && let Some(chord_display) = registry::display_chord_family(&local_refs) {
            let full_chord_display = full_paths.and_then(|paths| {
                let full_refs: Vec<&[KeyChord]> = paths.iter().map(Vec::as_slice).collect();
                registry::display_chord_family(&full_refs)
            });
            let first_action = &members[0].1;
            let order = registry::action_info(first_action).map_or(u16::MAX, |i| i.order);
            let origin = members
                .iter()
                .find_map(|(_, _, b)| {
                    matches!(b.origin, BindingOrigin::User(_)).then_some(b.origin)
                })
                .unwrap_or(members[0].2.origin);
            let runs_col = family.runs_label().to_owned();
            let details_runs = format!("rimz {runs_col}");
            let also = if family == ActionFamily::CardSlot {
                let mut out = Vec::new();
                if sidebar_has_digit_card_slots(sidebar_entries) {
                    out.push("1…9 in the sidebar".to_owned());
                }
                out
            } else {
                Vec::new()
            };
            items.push(PendingRoomRow {
                order,
                chord_sort: chord_display.clone(),
                row: KeyRowData {
                    group: group.clone(),
                    kind: KeyRowKind::Family { is_sidebar: false },
                    chord_display,
                    full_chord_display,
                    mode_label: mode_label.clone(),
                    action_id: family_action_id(family).to_owned(),
                    label: family.label().to_owned(),
                    runs_col,
                    runs_faint: false,
                    details_runs,
                    details_sidebar: None,
                    details_replaces: None,
                    also,
                    origin: origin.to_string(),
                    strip_note: None,
                    chord_match_indices: Vec::new(),
                    label_match_indices: Vec::new(),
                    runs_match_indices: Vec::new(),
                },
            });
        } else {
            for (_, action_id, binding) in members {
                non_family.push((action_id, binding));
            }
        }
    }

    for (action_id, binding) in non_family {
        let info = registry::action_info(&action_id);
        let order = info.map_or(u16::MAX, |i| i.order);
        let chord_display = registry::display_chord_path(&[binding.chord]);
        let full_chord_display = binding_full_chord(&binding);
        let also = collect_room_also(&action_id, mode, binding.chord, by_action, sidebar_entries);
        let (kind, label, runs_col, runs_faint, details_runs, details_sidebar, strip_note) =
            match &binding.runs {
                ActionRuns::Rimz(argv) => {
                    let owned: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
                    let label = info.map_or_else(|| action_id.clone(), |i| i.label.to_owned());
                    let runs_col = owned.join(" ");
                    let details_runs = command_line(&owned);
                    let strip_note = (action_id == "sidebar.focus")
                        .then(|| "back to your pane when pressed twice".to_owned());
                    (
                        KeyRowKind::RimzCommand { argv: owned },
                        label,
                        runs_col,
                        false,
                        details_runs,
                        None,
                        strip_note,
                    )
                }
                ActionRuns::PaletteTab(pm) => {
                    let label = info.map_or_else(|| action_id.clone(), |i| i.label.to_owned());
                    let cmd: Vec<String> = pm.command().iter().map(|s| (*s).to_owned()).collect();
                    (
                        KeyRowKind::PaletteTab {
                            mode: palette_mode_to_tab(*pm),
                            seed_worktree: false,
                        },
                        label,
                        "palette".to_owned(),
                        false,
                        command_line(&cmd),
                        None,
                        None,
                    )
                }
                ActionRuns::KeysHelp => {
                    let label = info.map_or_else(|| "Keys".to_owned(), |i| i.label.to_owned());
                    let cmd: Vec<String> = KeyPaletteMode::Keys
                        .command()
                        .iter()
                        .map(|s| (*s).to_owned())
                        .collect();
                    (
                        KeyRowKind::KeysHelp,
                        label,
                        "palette".to_owned(),
                        false,
                        command_line(&cmd),
                        None,
                        None,
                    )
                }
                ActionRuns::Mode(target_mode) => {
                    let label = info.map_or_else(|| action_id.clone(), |i| i.label.to_owned());
                    let details_runs = if action_id == "mode.exit" {
                        "returns to normal mode".to_owned()
                    } else {
                        format!("enters {} mode", mode_name(*target_mode))
                    };
                    (
                        KeyRowKind::ModeSwitch(*target_mode),
                        label,
                        "mode".to_owned(),
                        true,
                        details_runs,
                        None,
                        None,
                    )
                }
                ActionRuns::Mux { on_sidebar } => {
                    let label = info.map_or_else(|| action_id.clone(), |i| i.label.to_owned());
                    let details_runs = mux_action_details(&action_id, mux);
                    let details_sidebar = on_sidebar.map(|cmd| format!("rimz {}", cmd.join(" ")));
                    (
                        KeyRowKind::MuxAction,
                        label,
                        mux.as_str().to_owned(),
                        true,
                        details_runs,
                        details_sidebar,
                        None,
                    )
                }
                ActionRuns::Custom(argv) => {
                    let full = command_line(argv);
                    let kind = match data.custom_exclusion(argv) {
                        Some(class) => KeyRowKind::CustomExcluded(class),
                        None => KeyRowKind::CustomRun { argv: argv.clone() },
                    };
                    (
                        kind,
                        full.clone(),
                        "custom".to_owned(),
                        true,
                        full,
                        None,
                        None,
                    )
                }
            };
        let details_replaces = tmux_prefix_replaces(mux, mode, &chord_display, &action_id);
        let display_action_id = if matches!(binding.runs, ActionRuns::Custom(_)) {
            "custom".to_owned()
        } else {
            action_id
        };
        items.push(PendingRoomRow {
            order,
            chord_sort: chord_display.clone(),
            row: KeyRowData {
                group: group.clone(),
                kind,
                chord_display,
                full_chord_display,
                mode_label: mode_label.clone(),
                action_id: display_action_id,
                label,
                runs_col,
                runs_faint,
                details_runs,
                details_sidebar,
                details_replaces,
                also,
                origin: binding.origin.to_string(),
                strip_note,
                chord_match_indices: Vec::new(),
                label_match_indices: Vec::new(),
                runs_match_indices: Vec::new(),
            },
        });
    }

    items.sort_by(|a, b| {
        a.order
            .cmp(&b.order)
            .then_with(|| a.chord_sort.cmp(&b.chord_sort))
    });
    items.into_iter().map(|item| item.row).collect()
}

fn sidebar_has_digit_card_slots(entries: &[SidebarEntry]) -> bool {
    let mut digits = [false; 9];
    for entry in entries {
        if entry.family == Some(ActionFamily::CardSlot)
            && entry.sequence.len() == 1
            && let SidebarChord {
                key: SidebarKey::Char(ch),
                ctrl: false,
                alt: false,
            } = entry.sequence[0]
            && ('1'..='9').contains(&ch)
        {
            digits[(ch as u8 - b'1') as usize] = true;
        }
    }
    digits.into_iter().all(|present| present)
}

fn sentence_case(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn build_sidebar_rows(
    sidebar_entries: &[SidebarEntry],
    by_action: &BTreeMap<String, Vec<KeyBinding>>,
) -> Vec<KeyRowData> {
    let collapse_slots = sidebar_has_digit_card_slots(sidebar_entries);
    let mut emitted_slot_family = false;
    let mut out = Vec::new();

    for entry in sidebar_entries {
        if collapse_slots
            && entry.family == Some(ActionFamily::CardSlot)
            && entry.sequence.len() == 1
            && let SidebarChord {
                key: SidebarKey::Char(ch),
                ctrl: false,
                alt: false,
            } = entry.sequence[0]
            && ('1'..='9').contains(&ch)
        {
            if !emitted_slot_family {
                emitted_slot_family = true;
                let origin = sidebar_entries
                    .iter()
                    .find_map(|candidate| {
                        (candidate.family == Some(ActionFamily::CardSlot)
                            && candidate.origin == BindingOrigin::UserSidebar)
                            .then_some(candidate.origin)
                    })
                    .unwrap_or(entry.origin);
                out.push(KeyRowData {
                    group: KeyGroup::Sidebar,
                    kind: KeyRowKind::Family { is_sidebar: true },
                    chord_display: "1…9".to_owned(),
                    full_chord_display: Some("1…9".to_owned()),
                    mode_label: "in the sidebar".to_owned(),
                    action_id: family_action_id(ActionFamily::CardSlot).to_owned(),
                    label: ActionFamily::CardSlot.label().to_owned(),
                    runs_col: "sidebar".to_owned(),
                    runs_faint: true,
                    details_runs: "focuses card 1 to 9 in the sidebar".to_owned(),
                    details_sidebar: None,
                    details_replaces: None,
                    also: collect_sidebar_slot_family_also(by_action),
                    origin: origin.to_string(),
                    strip_note: None,
                    chord_match_indices: Vec::new(),
                    label_match_indices: Vec::new(),
                    runs_match_indices: Vec::new(),
                });
            }
            continue;
        }
        let chord_display = registry::display_sidebar_sequence(&entry.sequence);
        let also = collect_sidebar_also(entry.id, &entry.sequence, by_action, sidebar_entries);
        let (kind, runs_col, runs_faint, details_runs) = match entry.palette {
            Some(pm) => {
                let seed_worktree = entry.id == "palette.new_agent_worktree";
                let mut cmd: Vec<String> = pm.command().iter().map(|s| (*s).to_owned()).collect();
                if seed_worktree {
                    cmd.push("--new-worktree".to_owned());
                }
                (
                    KeyRowKind::PaletteTab {
                        mode: palette_mode_to_tab(pm),
                        seed_worktree,
                    },
                    "palette".to_owned(),
                    false,
                    command_line(&cmd),
                )
            }
            None => (
                KeyRowKind::SidebarAction,
                "sidebar".to_owned(),
                true,
                format!("{} in the sidebar", entry.label.to_lowercase()),
            ),
        };
        out.push(KeyRowData {
            group: KeyGroup::Sidebar,
            kind,
            chord_display: chord_display.clone(),
            full_chord_display: Some(chord_display),
            mode_label: "in the sidebar".to_owned(),
            action_id: entry.id.to_owned(),
            label: sentence_case(entry.label),
            runs_col,
            runs_faint,
            details_runs,
            details_sidebar: None,
            details_replaces: None,
            also,
            origin: entry.origin.to_string(),
            strip_note: None,
            chord_match_indices: Vec::new(),
            label_match_indices: Vec::new(),
            runs_match_indices: Vec::new(),
        });
    }
    out
}

fn reload_key_row() -> KeyRowData {
    KeyRowData {
        group: KeyGroup::PendingReload,
        kind: KeyRowKind::ReloadRow,
        chord_display: String::new(),
        full_chord_display: None,
        mode_label: "room".to_owned(),
        action_id: "reload".to_owned(),
        label: "reload".to_owned(),
        runs_col: "rebind open rooms now".to_owned(),
        runs_faint: false,
        details_runs: "rimz reload".to_owned(),
        details_sidebar: None,
        details_replaces: None,
        also: Vec::new(),
        origin: String::new(),
        strip_note: None,
        chord_match_indices: Vec::new(),
        label_match_indices: Vec::new(),
        runs_match_indices: Vec::new(),
    }
}

fn native_room_style_key_row() -> KeyRowData {
    KeyRowData {
        group: KeyGroup::Settings,
        kind: KeyRowKind::NativeRoomStyle,
        chord_display: String::new(),
        full_chord_display: None,
        mode_label: "setting".to_owned(),
        action_id: "room.style".to_owned(),
        label: "Room style".to_owned(),
        runs_col: "native · rimz binds the full keymap".to_owned(),
        runs_faint: false,
        details_runs: "rimz config set room.style ‹style›".to_owned(),
        details_sidebar: None,
        details_replaces: None,
        also: Vec::new(),
        origin: String::new(),
        strip_note: None,
        chord_match_indices: Vec::new(),
        label_match_indices: Vec::new(),
        runs_match_indices: Vec::new(),
    }
}

fn normalize_chord_text(text: &str, case_sensitive: bool) -> (String, Vec<usize>) {
    let mut norm = String::with_capacity(text.len());
    let mut char_map = Vec::with_capacity(text.len());
    let mut prev_space = true;
    for (idx, ch) in text.chars().enumerate() {
        let mapped = if ch == '+' || ch.is_whitespace() {
            ' '
        } else if case_sensitive {
            ch
        } else {
            ch.to_ascii_lowercase()
        };
        if mapped == ' ' {
            if !prev_space {
                norm.push(' ');
                char_map.push(idx);
                prev_space = true;
            }
        } else {
            norm.push(mapped);
            char_map.push(idx);
            prev_space = false;
        }
    }
    if norm.ends_with(' ') {
        norm.pop();
        char_map.pop();
    }
    (norm, char_map)
}

fn find_contiguous_indices(
    haystack: &str,
    needle: &str,
    case_sensitive: bool,
) -> Option<Vec<usize>> {
    if needle.is_empty() {
        return Some(Vec::new());
    }
    let hay_chars: Vec<char> = haystack.chars().collect();
    let needle_chars: Vec<char> = needle.chars().collect();
    if needle_chars.len() > hay_chars.len() {
        return None;
    }
    let eq = |a: char, b: char| {
        if case_sensitive {
            a == b
        } else {
            a.to_lowercase().eq(b.to_lowercase())
        }
    };
    for start in 0..=hay_chars.len() - needle_chars.len() {
        if needle_chars
            .iter()
            .enumerate()
            .all(|(off, &nc)| eq(hay_chars[start + off], nc))
        {
            return Some((start..start + needle_chars.len()).collect());
        }
    }
    None
}

fn matches_chord_query(row: &KeyRowData, query: &str, case_sensitive: bool) -> Option<Vec<usize>> {
    let (norm_q, _) = normalize_chord_text(query, case_sensitive);
    if norm_q.is_empty() {
        return None;
    }
    let (norm_local, local_map) = normalize_chord_text(&row.chord_display, case_sensitive);
    if let Some(norm_indices) = find_contiguous_indices(&norm_local, &norm_q, case_sensitive) {
        let mapped: Vec<usize> = norm_indices
            .into_iter()
            .filter_map(|i| local_map.get(i).copied())
            .collect();
        return Some(mapped);
    }
    if let Some(full) = row.full_chord_display.as_deref() {
        let (norm_full, _) = normalize_chord_text(full, case_sensitive);
        if find_contiguous_indices(&norm_full, &norm_q, case_sensitive).is_some() {
            return Some(Vec::new());
        }
    }
    if matches!(
        row.group,
        KeyGroup::Mode {
            mode: KeyMode::Prefix,
            ..
        }
    ) {
        let prefix_candidate = format!("prefix {}", row.chord_display);
        let (norm_prefix, _) = normalize_chord_text(&prefix_candidate, case_sensitive);
        if find_contiguous_indices(&norm_prefix, &norm_q, case_sensitive).is_some() {
            return Some(Vec::new());
        }
    }
    None
}

fn filter_key_row(mut row: KeyRowData, query: &str, case_sensitive: bool) -> Option<KeyRowData> {
    if let Some(indices) = find_contiguous_indices(&row.label, query, case_sensitive) {
        row.label_match_indices = indices;
        return Some(row);
    }
    if let Some(indices) = matches_chord_query(&row, query, case_sensitive) {
        row.chord_match_indices = indices;
        return Some(row);
    }
    if find_contiguous_indices(&row.action_id, query, case_sensitive).is_some() {
        return Some(row);
    }
    if let Some(indices) = find_contiguous_indices(&row.runs_col, query, case_sensitive) {
        row.runs_match_indices = indices;
        return Some(row);
    }
    if find_contiguous_indices(&row.details_runs, query, case_sensitive).is_some() {
        return Some(row);
    }
    None
}

fn key_row_id(row: &KeyRowData) -> String {
    match &row.kind {
        KeyRowKind::ReloadRow => "key:reload".to_owned(),
        KeyRowKind::NativeRoomStyle => "key:native-room-style".to_owned(),
        KeyRowKind::CustomRun { .. } | KeyRowKind::CustomExcluded(_) => format!(
            "key:{}:{}:custom:{}",
            row.mode_label, row.chord_display, row.details_runs
        ),
        _ => format!(
            "key:{}:{}:{}",
            row.mode_label, row.chord_display, row.action_id
        ),
    }
}

fn entry_from_key_row(row: KeyRowData, session: &str, opener: Option<&PaneId>) -> Entry {
    let action = match &row.kind {
        KeyRowKind::ReloadRow => Some(Action {
            args: vec!["reload".to_owned()],
            effect: Effect::Act,
        }),
        KeyRowKind::RimzCommand { argv } | KeyRowKind::CustomRun { argv } => Some(Action {
            args: key_rimz_args_with_session(argv, session, opener),
            effect: Effect::Act,
        }),
        KeyRowKind::NativeRoomStyle
        | KeyRowKind::PaletteTab { .. }
        | KeyRowKind::KeysHelp
        | KeyRowKind::MuxAction
        | KeyRowKind::ModeSwitch(_)
        | KeyRowKind::SidebarAction
        | KeyRowKind::CustomExcluded(_)
        | KeyRowKind::Family { .. } => None,
    };
    let id = key_row_id(&row);
    let label = row.label.clone();
    Entry {
        id,
        label,
        #[cfg(test)]
        meta: String::new(),
        #[cfg(test)]
        detail: String::new(),
        group: None,
        new_row: None,
        new_section: None,
        recent_display: None,
        rowless_group: None,
        closed_session: None,
        command_muted_suffix: None,
        continue_launch: None,
        highlight: None,
        action,
        command_row: None,
        key_row: Some(Box::new(row)),
    }
}

pub(super) fn build_key_entries(
    raw_query_after_prefix: &str,
    data: &KeysData,
    mux: MuxName,
    pending_reload: bool,
    session: &str,
    opener: Option<&PaneId>,
) -> Vec<Entry> {
    let query = raw_query_after_prefix.trim();
    let filtered = !query.is_empty();
    let case_sensitive = query.chars().any(char::is_uppercase);
    let by_action = registry::bindings_by_action(&data.room_keymap);
    let sidebar_entries = registry::sidebar_bindings(&data.sidebar_keymap);

    let mut rows = Vec::new();
    if pending_reload {
        let row = reload_key_row();
        if !filtered {
            rows.push(row);
        } else if let Some(matched) = filter_key_row(row, query, case_sensitive) {
            rows.push(matched);
        }
    }

    for mode in registry::MODE_ORDER {
        let mode_rows =
            build_room_mode_rows(mode, data, mux, &by_action, &sidebar_entries, filtered);
        for row in mode_rows {
            if !filtered {
                rows.push(row);
            } else if let Some(matched) = filter_key_row(row, query, case_sensitive) {
                rows.push(matched);
            }
        }
    }

    let sidebar_rows = build_sidebar_rows(&sidebar_entries, &by_action);
    for row in sidebar_rows {
        if !filtered {
            rows.push(row);
        } else if let Some(matched) = filter_key_row(row, query, case_sensitive) {
            rows.push(matched);
        }
    }

    if data.is_native() {
        let row = native_room_style_key_row();
        if !filtered {
            rows.push(row);
        } else if let Some(matched) = filter_key_row(row, query, case_sensitive) {
            rows.push(matched);
        }
    }

    rows.into_iter()
        .map(|row| entry_from_key_row(row, session, opener))
        .collect()
}
