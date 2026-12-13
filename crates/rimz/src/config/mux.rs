use serde::{Deserialize, Serialize};

use crate::ids::MuxName;

use super::{MachineConfig, ThemeConfig};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct RoomConfig {
    pub style: RoomStyle,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RoomStyle {
    #[default]
    Native,
    Rimz,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MuxConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<MuxName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_bar: Option<MuxStatusBar>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MuxStatusBar {
    #[default]
    On,
    Compact,
    Off,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MultiplexerConfig {
    pub status_bar: MuxStatusBar,
    pub zellij: ZellijConfig,
    pub tmux: TmuxConfig,
    pub theme: ThemeConfig,
}

impl From<&MachineConfig> for MultiplexerConfig {
    fn from(config: &MachineConfig) -> Self {
        Self {
            status_bar: config.mux.status_bar.unwrap_or(match config.room.style {
                RoomStyle::Native => MuxStatusBar::On,
                RoomStyle::Rimz => MuxStatusBar::Off,
            }),
            zellij: config.zellij.clone(),
            tmux: config.tmux.clone(),
            theme: config.theme.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct ZellijConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mouse_mode: Option<bool>,
    pub mouse_click_through: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advanced_mouse_actions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mouse_hover_effects: Option<bool>,
    pub focus_follows_mouse: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_frames: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_force_close: Option<ZellijForceClose>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scroll_buffer_size: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_startup_tips: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_release_notes: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_clipboard: Option<ZellijClipboard>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_on_select: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub support_kitty_keyboard_protocol: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub osc8_hyperlinks: Option<bool>,
    pub session_serialization: bool,
    pub disable_session_metadata: bool,
}

impl Default for ZellijConfig {
    fn default() -> Self {
        Self {
            mouse_mode: None,
            mouse_click_through: true,
            advanced_mouse_actions: None,
            mouse_hover_effects: None,
            focus_follows_mouse: false,
            pane_frames: None,
            on_force_close: None,
            scroll_buffer_size: None,
            show_startup_tips: None,
            show_release_notes: None,
            copy_clipboard: None,
            copy_on_select: None,
            support_kitty_keyboard_protocol: None,
            osc8_hyperlinks: None,
            session_serialization: false,
            disable_session_metadata: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ZellijForceClose {
    #[default]
    Detach,
    Quit,
}

impl ZellijForceClose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Detach => "detach",
            Self::Quit => "quit",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ZellijClipboard {
    #[default]
    System,
    Primary,
}

impl ZellijClipboard {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Primary => "primary",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct TmuxConfig {
    pub mouse: bool,
    pub focus_events: bool,
    pub history_limit: u32,
    pub allow_passthrough: bool,
    pub set_clipboard: TmuxSetClipboard,
    pub extended_keys: bool,
    pub extended_keys_format: TmuxExtendedKeysFormat,
    pub escape_time_ms: u32,
    pub renumber_windows: bool,
    pub aggressive_resize: bool,
    pub pane_border_status: TmuxPaneBorderStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_border_lines: Option<TmuxPaneBorderLines>,
}

impl TmuxConfig {
    pub const INT_MAX: u32 = i32::MAX as u32;
}

impl Default for TmuxConfig {
    fn default() -> Self {
        Self {
            mouse: true,
            focus_events: true,
            history_limit: 100_000,
            allow_passthrough: true,
            set_clipboard: TmuxSetClipboard::On,
            extended_keys: true,
            extended_keys_format: TmuxExtendedKeysFormat::CsiU,
            escape_time_ms: 10,
            renumber_windows: true,
            aggressive_resize: true,
            pane_border_status: TmuxPaneBorderStatus::Top,
            pane_border_lines: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TmuxSetClipboard {
    Off,
    External,
    #[default]
    On,
}

impl TmuxSetClipboard {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::External => "external",
            Self::On => "on",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub enum TmuxExtendedKeysFormat {
    #[default]
    #[serde(rename = "csi-u")]
    CsiU,
    #[serde(rename = "xterm")]
    Xterm,
}

impl TmuxExtendedKeysFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CsiU => "csi-u",
            Self::Xterm => "xterm",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TmuxPaneBorderStatus {
    Off,
    #[default]
    Top,
    Bottom,
    Inherit,
}

impl TmuxPaneBorderStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Inherit => "inherit",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TmuxPaneBorderLines {
    Single,
    Double,
    Heavy,
    #[default]
    Simple,
}

impl TmuxPaneBorderLines {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Double => "double",
            Self::Heavy => "heavy",
            Self::Simple => "simple",
        }
    }
}
