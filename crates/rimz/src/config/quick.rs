use std::path::PathBuf;

use super::keys::bundled_keymap_list;
use super::{ConfigEditor, DEFAULT_SCHEME, RoomStyle, scheme_swatches};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuickSetting {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CurrentValue {
    Unset,
    Set(String),
    Invalid { raw: String, reason: String },
    Unreadable { path: PathBuf, reason: String },
}

pub const QUICK_SETTINGS: &[QuickSetting] = &[
    QuickSetting {
        key: "theme.scheme",
        label: "Theme",
        summary: "Colours for every sidebar and this palette.",
        default_display: DEFAULT_SCHEME,
        apply: QuickApply::Live,
        takes_effect: "every sidebar repaints within 2 s; this palette repaints now",
    },
    QuickSetting {
        key: "theme.style",
        label: "Theme style",
        summary: "Glyph and colour preset for every sidebar and this palette.",
        default_display: "default",
        apply: QuickApply::Live,
        takes_effect: "every sidebar repaints within 2 s; this palette repaints now",
    },
    QuickSetting {
        key: "theme.mode",
        label: "Colour depth",
        summary: "Terminal colour mode for sidebars and this palette.",
        default_display: "auto",
        apply: QuickApply::Live,
        takes_effect: "every sidebar repaints within 2 s; this palette repaints now",
    },
    QuickSetting {
        key: "theme.display.width_percent",
        label: "Sidebar width",
        summary: "Target sidebar pane width as a percentage of the room.",
        default_display: "auto",
        apply: QuickApply::NewSidebars,
        takes_effect: "new sidebars; press = in an open sidebar to resize it",
    },
    QuickSetting {
        key: "theme.display.card_density",
        label: "Card density",
        summary: "How much detail resting agent cards show in the sidebar.",
        default_display: "auto",
        apply: QuickApply::Live,
        takes_effect: "every sidebar redraws within 2 s",
    },
    QuickSetting {
        key: "theme.pets.enabled",
        label: "Pets",
        summary: "Show a companion pet in the sidebar footer.",
        default_display: "off",
        apply: QuickApply::Live,
        takes_effect: "every sidebar updates within 2 s",
    },
    QuickSetting {
        key: "room.style",
        label: "Room style",
        summary: "Whether RimZ binds a full room keymap or leaves your multiplexer keys alone.",
        default_display: "native",
        apply: QuickApply::NewRoomsOrReload,
        takes_effect: "new rooms; open rooms rebind on reload",
    },
    QuickSetting {
        key: "keys.keymap",
        label: "Keymap",
        summary: "Bundled keymap preset used when room style is rimz.",
        default_display: "rimz",
        apply: QuickApply::NewRoomsOrReload,
        takes_effect: "new rooms; open rooms rebind on reload",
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
        match self.key {
            "theme.scheme" => {
                let mut out = vec![set_value(self.key, DEFAULT_SCHEME, DEFAULT_SCHEME, true)];
                for swatch in scheme_swatches() {
                    if swatch.name != DEFAULT_SCHEME {
                        out.push(set_value(self.key, &swatch.name, &swatch.name, false));
                    }
                }
                out
            }
            "theme.style" => vec![
                set_value(self.key, "default", "default", true),
                set_value(self.key, "modern", "modern", false),
            ],
            "theme.mode" => vec![
                set_value(self.key, "auto", "auto", true),
                set_value(self.key, "truecolor", "truecolor", false),
                set_value(self.key, "256", "256", false),
            ],
            "theme.display.width_percent" => {
                let mut out = vec![unset_value(self.key, "auto", true)];
                for percent in (20u16..=50).step_by(5) {
                    let display = format!("{percent}%");
                    let raw = percent.to_string();
                    out.push(set_value(self.key, &display, &raw, false));
                }
                out
            }
            "theme.display.card_density" => vec![
                set_value(self.key, "auto", "auto", true),
                set_value(self.key, "expanded", "expanded", false),
                set_value(self.key, "compact", "compact", false),
            ],
            "theme.pets.enabled" => vec![
                set_value(self.key, "off", "false", true),
                set_value(self.key, "on", "true", false),
            ],
            "room.style" => vec![
                set_value(self.key, "native", "native", true),
                set_value(self.key, "rimz", "rimz", false),
            ],
            "keys.keymap" => bundled_keymap_list()
                .map(|name| set_value(self.key, name, name, name == self.default_display))
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn undo_argv(&self) -> Vec<String> {
        vec!["config".to_owned(), "unset".to_owned(), self.key.to_owned()]
    }

    pub fn after_write(&self, display_value: &str, room_style: RoomStyle) -> AfterWrite {
        match self.key {
            "theme.scheme" | "theme.style" | "theme.mode" => AfterWrite {
                sentence: format!(
                    "{} = \"{display_value}\" · sidebars repaint within 2 s",
                    self.key
                ),
                offers_reload: false,
            },
            "theme.display.width_percent" => AfterWrite {
                sentence: format!(
                    "width {display_value} · new sidebars; press = in one to resize it"
                ),
                offers_reload: false,
            },
            "theme.display.card_density" => AfterWrite {
                sentence: format!(
                    "{} = \"{display_value}\" · sidebars redraw within 2 s",
                    self.key
                ),
                offers_reload: false,
            },
            "theme.pets.enabled" => AfterWrite {
                sentence: if display_value == "on" {
                    "pets on · sidebars show them within 2 s".to_owned()
                } else {
                    "pets off · sidebars hide them within 2 s".to_owned()
                },
                offers_reload: false,
            },
            "room.style" => AfterWrite {
                sentence: format!("room.style = \"{display_value}\" · open rooms rebind on reload"),
                offers_reload: true,
            },
            "keys.keymap" => match room_style {
                RoomStyle::Rimz => AfterWrite {
                    sentence: format!(
                        "keys.keymap = \"{display_value}\" · open rooms rebind on reload"
                    ),
                    offers_reload: true,
                },
                RoomStyle::Native => AfterWrite {
                    sentence: format!(
                        "keys.keymap = \"{display_value}\" · used once room style is rimz"
                    ),
                    offers_reload: false,
                },
            },
            _ => AfterWrite {
                sentence: format!("{} = \"{display_value}\"", self.key),
                offers_reload: false,
            },
        }
    }
}

pub fn current(editor: &ConfigEditor) -> Vec<(&'static QuickSetting, CurrentValue)> {
    let _ = editor;
    QUICK_SETTINGS
        .iter()
        .map(|setting| (setting, CurrentValue::Unset))
        .collect()
}
