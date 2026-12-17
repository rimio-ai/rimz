use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::color::ThemeMode;
use super::display::CardDensityMode;
use super::keys::{bundled_keymap_list, bundled_keymap_names, is_bundled_keymap};
use super::scheme::{theme_names, validate_explicit_scheme};
use super::theme::ThemeStyle;
use super::{ConfigEditor, DEFAULT_SCHEME, MachineConfigFileKind, RoomStyle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickApply {
    Live,
    NewSidebars,
    Reload,
    NewRoomsOrReload,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickValue {
    pub display: String,
    pub argv: Vec<String>,
    pub is_default: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum QuickSettingKind {
    ThemeScheme,
    ThemeStyle,
    ThemeMode,
    SidebarWidth,
    CardDensity,
    PetsEnabled,
    RoomStyle,
    Keymap,
}

impl QuickSettingKind {
    fn file(self) -> MachineConfigFileKind {
        match self {
            Self::ThemeScheme
            | Self::ThemeStyle
            | Self::ThemeMode
            | Self::SidebarWidth
            | Self::CardDensity
            | Self::PetsEnabled => MachineConfigFileKind::Theme,
            Self::RoomStyle | Self::Keymap => MachineConfigFileKind::Core,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuickSetting {
    kind: QuickSettingKind,
    pub key: &'static str,
    pub label: &'static str,
    pub summary: &'static str,
    pub default_display: &'static str,
    pub apply: QuickApply,
    pub takes_effect: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AfterWrite {
    pub sentence: String,
    pub offers_reload: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IgnoredFile {
    pub file_name: &'static str,
    pub reader: &'static str,
    pub invalid_key: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CurrentValue {
    Unset,
    Set(String),
    NotInEffect { value: String, ignored: IgnoredFile },
    Invalid { raw: String, reason: String },
    Unreadable { path: PathBuf, reason: String },
}

pub const QUICK_SETTINGS: &[QuickSetting] = &[
    QuickSetting {
        kind: QuickSettingKind::ThemeScheme,
        key: "theme.scheme",
        label: "Theme",
        summary: "Colours for every sidebar and this palette.",
        default_display: DEFAULT_SCHEME,
        apply: QuickApply::Live,
        takes_effect: "every sidebar repaints within 2 s; this palette repaints now",
    },
    QuickSetting {
        kind: QuickSettingKind::ThemeStyle,
        key: "theme.style",
        label: "Theme style",
        summary: "Glyph and colour preset for every sidebar and this palette.",
        default_display: "default",
        apply: QuickApply::Live,
        takes_effect: "every sidebar repaints within 2 s; this palette repaints now",
    },
    QuickSetting {
        kind: QuickSettingKind::ThemeMode,
        key: "theme.mode",
        label: "Colour depth",
        summary: "Terminal colour mode for sidebars and this palette.",
        default_display: "auto",
        apply: QuickApply::Live,
        takes_effect: "every sidebar repaints within 2 s; this palette repaints now",
    },
    QuickSetting {
        kind: QuickSettingKind::SidebarWidth,
        key: "theme.display.width_percent",
        label: "Sidebar width",
        summary: "Target sidebar pane width as a percentage of the room.",
        default_display: "auto",
        apply: QuickApply::NewSidebars,
        takes_effect: "new sidebars; press = in an open sidebar to resize it, which also drops a width you dragged",
    },
    QuickSetting {
        kind: QuickSettingKind::CardDensity,
        key: "theme.display.card_density",
        label: "Card density",
        summary: "How much detail resting agent cards show in the sidebar.",
        default_display: "auto",
        apply: QuickApply::Live,
        takes_effect: "every sidebar redraws within 2 s",
    },
    QuickSetting {
        kind: QuickSettingKind::PetsEnabled,
        key: "theme.pets.enabled",
        label: "Pets",
        summary: "Show a companion pet in the sidebar footer.",
        default_display: "off",
        apply: QuickApply::Live,
        takes_effect: "every sidebar updates within 2 s; turning on can download the pet's images once, and with width on auto the sidebar grows to 30%",
    },
    QuickSetting {
        kind: QuickSettingKind::RoomStyle,
        key: "room.style",
        label: "Room style",
        summary: "Whether RimZ binds a full room keymap or leaves your multiplexer keys alone.",
        default_display: "native",
        apply: QuickApply::NewRoomsOrReload,
        takes_effect: "new rooms; open rooms rebind on reload (on Zellij, going back to native restores your own keys only after you detach and reattach)",
    },
    QuickSetting {
        kind: QuickSettingKind::Keymap,
        key: "keys.keymap",
        label: "Keymap",
        summary: "Bundled keymap preset used when room style is rimz.",
        default_display: "rimz",
        apply: QuickApply::NewRoomsOrReload,
        takes_effect: "new rooms; open rooms rebind on reload; used only while room.style is rimz",
    },
];

fn set_value(key: &str, display: &str, raw: &str, is_default: bool) -> QuickValue {
    QuickValue {
        display: display.to_owned(),
        argv: vec![
            "config".to_owned(),
            "set".to_owned(),
            key.to_owned(),
            raw.to_owned(),
        ],
        is_default,
    }
}

fn unset_value(key: &str, display: &str, is_default: bool) -> QuickValue {
    QuickValue {
        display: display.to_owned(),
        argv: vec!["config".to_owned(), "unset".to_owned(), key.to_owned()],
        is_default,
    }
}

impl QuickSetting {
    pub fn values(&self) -> Vec<QuickValue> {
        match self.kind {
            QuickSettingKind::ThemeScheme => {
                let mut out = vec![set_value(self.key, DEFAULT_SCHEME, DEFAULT_SCHEME, true)];
                for name in theme_names() {
                    if name != DEFAULT_SCHEME {
                        out.push(set_value(self.key, name, name, false));
                    }
                }
                out
            }
            QuickSettingKind::ThemeStyle => vec![
                set_value(self.key, "default", "default", true),
                set_value(self.key, "modern", "modern", false),
            ],
            QuickSettingKind::ThemeMode => vec![
                set_value(self.key, "auto", "auto", true),
                set_value(self.key, "truecolor", "truecolor", false),
                set_value(self.key, "256", "256", false),
            ],
            QuickSettingKind::SidebarWidth => {
                let mut out = vec![unset_value(self.key, "auto", true)];
                for percent in (20u16..=50).step_by(5) {
                    let display = format!("{percent}%");
                    let raw = percent.to_string();
                    out.push(set_value(self.key, &display, &raw, false));
                }
                out
            }
            QuickSettingKind::CardDensity => vec![
                set_value(self.key, "auto", "auto", true),
                set_value(self.key, "expanded", "expanded", false),
                set_value(self.key, "compact", "compact", false),
            ],
            QuickSettingKind::PetsEnabled => vec![
                set_value(self.key, "off", "false", true),
                set_value(self.key, "on", "true", false),
            ],
            QuickSettingKind::RoomStyle => vec![
                set_value(self.key, "native", "native", true),
                set_value(self.key, "rimz", "rimz", false),
            ],
            QuickSettingKind::Keymap => bundled_keymap_list()
                .map(|name| set_value(self.key, name, name, name == self.default_display))
                .collect(),
        }
    }

    pub fn undo_argv(&self) -> Vec<String> {
        vec!["config".to_owned(), "unset".to_owned(), self.key.to_owned()]
    }

    pub fn after_write(&self, display_value: &str, room_style: RoomStyle) -> AfterWrite {
        match self.kind {
            QuickSettingKind::ThemeScheme
            | QuickSettingKind::ThemeStyle
            | QuickSettingKind::ThemeMode => AfterWrite {
                sentence: format!(
                    "{} {display_value} · sidebars repaint within 2 s",
                    self.label
                ),
                offers_reload: false,
            },
            QuickSettingKind::SidebarWidth => AfterWrite {
                sentence: format!(
                    "width {display_value} · new sidebars; press = in one to resize it"
                ),
                offers_reload: false,
            },
            QuickSettingKind::CardDensity => AfterWrite {
                sentence: format!(
                    "{} {display_value} · sidebars redraw within 2 s",
                    self.label
                ),
                offers_reload: false,
            },
            QuickSettingKind::PetsEnabled => AfterWrite {
                sentence: if display_value == "on" {
                    "pets on · sidebars show them within 2 s".to_owned()
                } else {
                    "pets off · sidebars hide them within 2 s".to_owned()
                },
                offers_reload: false,
            },
            QuickSettingKind::RoomStyle => AfterWrite {
                sentence: format!(
                    "{} {display_value} · open rooms rebind on reload",
                    self.label
                ),
                offers_reload: true,
            },
            QuickSettingKind::Keymap => match room_style {
                RoomStyle::Rimz => AfterWrite {
                    sentence: format!(
                        "{} {display_value} · open rooms rebind on reload",
                        self.label
                    ),
                    offers_reload: true,
                },
                RoomStyle::Native => AfterWrite {
                    sentence: format!(
                        "{} {display_value} · used once room style is rimz",
                        self.label
                    ),
                    offers_reload: false,
                },
            },
        }
    }
}

enum LoadedFile {
    Missing,
    Parsed {
        table: toml::Table,
        ignored: Option<IgnoredFile>,
    },
    Unreadable {
        path: PathBuf,
        reason: String,
    },
}

fn load_file(kind: MachineConfigFileKind, path: PathBuf) -> LoadedFile {
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err)
            if err.kind() == ErrorKind::NotFound
                && !crate::disk::entry_exists(&path).unwrap_or(true) =>
        {
            return LoadedFile::Missing;
        }
        Err(err) => {
            return LoadedFile::Unreadable {
                path,
                reason: err.to_string(),
            };
        }
    };
    let table = match toml::from_str::<toml::Table>(&text) {
        Ok(table) => table,
        Err(err) => {
            return LoadedFile::Unreadable {
                path,
                reason: err.message().to_owned(),
            };
        }
    };
    let ignored = rejects(kind, &path, &text).then(|| IgnoredFile {
        file_name: kind.file_name(),
        reader: if kind == MachineConfigFileKind::Theme {
            "the sidebar"
        } else {
            "RimZ"
        },
        invalid_key: invalid_key(kind, &path, &table),
    });
    LoadedFile::Parsed { table, ignored }
}

fn rejects(kind: MachineConfigFileKind, path: &Path, text: &str) -> bool {
    if kind == MachineConfigFileKind::Theme {
        super::parse_theme_text_collecting(path, text).is_err()
    } else {
        super::parse_core_text_collecting(path, text).is_err()
    }
}

fn invalid_key(
    kind: MachineConfigFileKind,
    path: &Path,
    table: &toml::Table,
) -> Option<&'static str> {
    QUICK_SETTINGS
        .iter()
        .filter(|setting| setting.kind.file() == kind)
        .find(|setting| {
            let LeafLookup::Present(value) = lookup_leaf(table, setting.key) else {
                return false;
            };
            let alone = setting
                .key
                .rsplit('.')
                .fold(value.clone(), |inner, segment| {
                    toml::Value::Table(toml::Table::from_iter([(segment.to_owned(), inner)]))
                });
            toml::to_string(&alone).is_ok_and(|text| rejects(kind, path, &text))
        })
        .map(|setting| setting.key.strip_prefix("theme.").unwrap_or(setting.key))
}

enum LeafLookup<'a> {
    Absent,
    Present(&'a toml::Value),
    BadParent { raw: String, reason: String },
}

fn lookup_leaf<'a>(root: &'a toml::Table, key: &str) -> LeafLookup<'a> {
    let mut segments = key.split('.').peekable();
    let mut current = root;
    while let Some(segment) = segments.next() {
        let Some(next) = current.get(segment) else {
            return LeafLookup::Absent;
        };
        if segments.peek().is_none() {
            return LeafLookup::Present(next);
        }
        let Some(table) = next.as_table() else {
            return LeafLookup::BadParent {
                raw: next.to_string(),
                reason: format!("expected table for `{segment}`"),
            };
        };
        current = table;
    }
    LeafLookup::Absent
}

fn decode_leaf(kind: QuickSettingKind, value: &toml::Value) -> CurrentValue {
    match kind {
        QuickSettingKind::ThemeScheme => match value.as_str() {
            Some(name) => match validate_explicit_scheme(name) {
                Ok(()) => CurrentValue::Set(name.to_owned()),
                Err(reason) => CurrentValue::Invalid {
                    raw: value.to_string(),
                    reason,
                },
            },
            None => CurrentValue::Invalid {
                raw: value.to_string(),
                reason: "theme.scheme must be a string".to_owned(),
            },
        },
        QuickSettingKind::ThemeStyle => match value.clone().try_into::<ThemeStyle>() {
            Ok(ThemeStyle::Default) => CurrentValue::Set("default".to_owned()),
            Ok(ThemeStyle::Modern) => CurrentValue::Set("modern".to_owned()),
            Err(err) => CurrentValue::Invalid {
                raw: value.to_string(),
                reason: err.message().to_owned(),
            },
        },
        QuickSettingKind::ThemeMode => match value.clone().try_into::<ThemeMode>() {
            Ok(ThemeMode::Auto) => CurrentValue::Set("auto".to_owned()),
            Ok(ThemeMode::Truecolor) => CurrentValue::Set("truecolor".to_owned()),
            Ok(ThemeMode::Indexed) => CurrentValue::Set("256".to_owned()),
            Err(err) => CurrentValue::Invalid {
                raw: value.to_string(),
                reason: err.message().to_owned(),
            },
        },
        QuickSettingKind::SidebarWidth => match value.clone().try_into::<u16>() {
            Ok(percent) => CurrentValue::Set(format!("{percent}%")),
            Err(err) => CurrentValue::Invalid {
                raw: value.to_string(),
                reason: err.message().to_owned(),
            },
        },
        QuickSettingKind::CardDensity => match value.clone().try_into::<CardDensityMode>() {
            Ok(CardDensityMode::Auto) => CurrentValue::Set("auto".to_owned()),
            Ok(CardDensityMode::Expanded) => CurrentValue::Set("expanded".to_owned()),
            Ok(CardDensityMode::Compact) => CurrentValue::Set("compact".to_owned()),
            Err(err) => CurrentValue::Invalid {
                raw: value.to_string(),
                reason: err.message().to_owned(),
            },
        },
        QuickSettingKind::PetsEnabled => match value.as_bool() {
            Some(true) => CurrentValue::Set("on".to_owned()),
            Some(false) => CurrentValue::Set("off".to_owned()),
            None => CurrentValue::Invalid {
                raw: value.to_string(),
                reason: "theme.pets.enabled must be a boolean".to_owned(),
            },
        },
        QuickSettingKind::RoomStyle => match value.clone().try_into::<RoomStyle>() {
            Ok(RoomStyle::Native) => CurrentValue::Set("native".to_owned()),
            Ok(RoomStyle::Rimz) => CurrentValue::Set("rimz".to_owned()),
            Err(err) => CurrentValue::Invalid {
                raw: value.to_string(),
                reason: err.message().to_owned(),
            },
        },
        QuickSettingKind::Keymap => match value.as_str() {
            Some(name) if is_bundled_keymap(name) => CurrentValue::Set(name.to_owned()),
            Some(_) | None => CurrentValue::Invalid {
                raw: value.to_string(),
                reason: format!("keys.keymap must be {}", bundled_keymap_names()),
            },
        },
    }
}

fn read_setting(file: &LoadedFile, setting: &QuickSetting) -> CurrentValue {
    match file {
        LoadedFile::Missing => CurrentValue::Unset,
        LoadedFile::Unreadable { path, reason } => CurrentValue::Unreadable {
            path: path.clone(),
            reason: reason.clone(),
        },
        LoadedFile::Parsed { table, ignored } => match lookup_leaf(table, setting.key) {
            LeafLookup::Absent => CurrentValue::Unset,
            LeafLookup::Present(value) => match (decode_leaf(setting.kind, value), ignored) {
                (CurrentValue::Set(value), Some(ignored)) => CurrentValue::NotInEffect {
                    value,
                    ignored: *ignored,
                },
                (decoded, _) => decoded,
            },
            LeafLookup::BadParent { raw, reason } => CurrentValue::Invalid { raw, reason },
        },
    }
}

pub fn current(editor: &ConfigEditor) -> Vec<(&'static QuickSetting, CurrentValue)> {
    let files = editor.files();
    let [core, theme] = [MachineConfigFileKind::Core, MachineConfigFileKind::Theme]
        .map(|kind| load_file(kind, files.path(kind)));
    QUICK_SETTINGS
        .iter()
        .map(|setting| {
            let file = if setting.kind.file() == MachineConfigFileKind::Theme {
                &theme
            } else {
                &core
            };
            (setting, read_setting(file, setting))
        })
        .collect()
}

#[cfg(test)]
mod tests;
