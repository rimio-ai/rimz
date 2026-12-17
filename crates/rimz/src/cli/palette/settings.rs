use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::OnceLock;

use rimz::config::quick::{
    CurrentValue, IgnoredFile, QUICK_SETTINGS, QuickSetting, QuickValue, current,
};
use rimz::config::{ConfigEditor, RoomStyle, SchemeSwatch, scheme_swatches};

use super::Mode;
use super::commands::{CommandGroup, CommandRowData, CommandRowKind};
use super::model::{Action, Effect, Entry, InputMode, command_line};
use super::score::{FieldKind, MatchClass, match_field};
use crate::cli::catalog::RunKind;

static UNSET_VALUE: CurrentValue = CurrentValue::Unset;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum SettingsState {
    #[default]
    Unloaded,
    Loaded {
        values: Vec<(&'static QuickSetting, CurrentValue)>,
        in_memory_only: bool,
    },
}

impl SettingsState {
    pub(super) fn load_from_disk() -> Self {
        Self::Loaded {
            values: current(&ConfigEditor::machine()),
            in_memory_only: false,
        }
    }

    #[cfg(test)]
    pub(super) fn from_values(values: Vec<(&'static QuickSetting, CurrentValue)>) -> Self {
        Self::Loaded {
            values,
            in_memory_only: true,
        }
    }

    pub(super) fn is_in_memory(&self) -> bool {
        matches!(
            self,
            Self::Loaded {
                in_memory_only: true,
                ..
            }
        )
    }

    pub(super) fn reload_from_disk(&mut self) {
        if matches!(
            self,
            Self::Loaded {
                in_memory_only: true,
                ..
            }
        ) {
            return;
        }
        *self = Self::load_from_disk();
    }

    pub(super) fn apply_in_memory(&mut self, key: &str, value: CurrentValue) {
        match self {
            Self::Loaded {
                values,
                in_memory_only: true,
            } => {
                if let Some((_, existing)) = values.iter_mut().find(|(s, _)| s.key == key) {
                    *existing = value;
                } else if let Some(setting) = setting_by_key(key) {
                    values.push((setting, value));
                }
            }
            Self::Unloaded => {
                let mut values: Vec<(&'static QuickSetting, CurrentValue)> = QUICK_SETTINGS
                    .iter()
                    .map(|setting| {
                        let val = if setting.key == key {
                            value.clone()
                        } else {
                            CurrentValue::Unset
                        };
                        (setting, val)
                    })
                    .collect();
                if !values.iter().any(|(s, _)| s.key == key)
                    && let Some(setting) = setting_by_key(key)
                {
                    values.push((setting, value));
                }
                *self = Self::Loaded {
                    values,
                    in_memory_only: true,
                };
            }
            Self::Loaded {
                in_memory_only: false,
                ..
            } => {}
        }
    }

    pub(super) fn value_of(&self, key: &str) -> &CurrentValue {
        match self {
            Self::Loaded { values, .. } => values
                .iter()
                .find(|(setting, _)| setting.key == key)
                .map_or(&UNSET_VALUE, |(_, value)| value),
            Self::Unloaded => &UNSET_VALUE,
        }
    }

    pub(super) fn effective_room_style(&self) -> RoomStyle {
        match self.value_of("room.style") {
            CurrentValue::Set(value) if value == "rimz" => RoomStyle::Rimz,
            _ => RoomStyle::Native,
        }
    }
}

pub(super) fn setting_by_key(key: &str) -> Option<&'static QuickSetting> {
    QUICK_SETTINGS.iter().find(|setting| setting.key == key)
}

pub(super) fn is_theme_key(key: &str) -> bool {
    matches!(key, "theme.scheme" | "theme.style" | "theme.mode")
}

pub(super) fn scheme_swatch(name: &str) -> Option<&'static SchemeSwatch> {
    static SWATCHES: OnceLock<HashMap<String, SchemeSwatch>> = OnceLock::new();
    let map = SWATCHES.get_or_init(|| {
        scheme_swatches()
            .into_iter()
            .map(|swatch| (swatch.name.clone(), swatch))
            .collect()
    });
    map.get(name)
}

pub(super) fn crumb_label(setting: &QuickSetting) -> &'static str {
    match setting.key {
        "theme.scheme" => "scheme",
        "theme.style" => "style",
        "theme.mode" => "depth",
        "theme.display.width_percent" => "width",
        "theme.display.card_density" => "density",
        "theme.pets.enabled" => "pets",
        "room.style" => "style",
        "keys.keymap" => "keymap",
        _ => "value",
    }
}

pub(super) fn value_placeholder(setting: &QuickSetting) -> &'static str {
    match setting.key {
        "theme.scheme" => "‹scheme›",
        "theme.style" => "‹style›",
        "theme.mode" => "‹mode›",
        "theme.display.width_percent" => "‹percent›",
        "theme.display.card_density" => "‹density›",
        "theme.pets.enabled" => "‹on|off›",
        "room.style" => "‹style›",
        "keys.keymap" => "‹keymap›",
        _ => "‹value›",
    }
}

pub(super) fn setting_row_footer(setting: &QuickSetting) -> String {
    format!(
        "$ rimz config set {} {}",
        setting.key,
        value_placeholder(setting)
    )
}

pub(super) fn setting_undo_text(setting: &QuickSetting) -> String {
    format!(
        "pick {}, or {}",
        setting.default_display,
        command_line(&setting.undo_argv())
    )
}

pub(super) fn row_value_display(
    setting: &QuickSetting,
    value: &CurrentValue,
    room_style: RoomStyle,
) -> String {
    match value {
        CurrentValue::Unset => {
            if setting.key == "keys.keymap" && room_style == RoomStyle::Native {
                format!("{} · unused under native", setting.default_display)
            } else if setting.default_display == "default" {
                "default".to_owned()
            } else {
                format!("{} · default", setting.default_display)
            }
        }
        CurrentValue::Set(val) => {
            if setting.key == "keys.keymap" && room_style == RoomStyle::Native {
                format!("{val} · unused under native")
            } else {
                val.clone()
            }
        }
        CurrentValue::NotInEffect { value, .. } => format!("{value} · not in effect"),
        CurrentValue::Invalid { raw, .. } => format!("{raw} · invalid"),
        CurrentValue::Unreadable { .. } => "config unreadable".to_owned(),
    }
}

pub(super) fn details_now_display(setting: &QuickSetting, value: &CurrentValue) -> String {
    match value {
        CurrentValue::Unset => {
            if setting.default_display == "default" {
                "default".to_owned()
            } else {
                format!("{} · default", setting.default_display)
            }
        }
        CurrentValue::Set(val) => val.clone(),
        CurrentValue::NotInEffect { value, .. } => format!("{value} · not in effect"),
        CurrentValue::Invalid { raw, reason } => format!("{raw} · invalid ({reason})"),
        CurrentValue::Unreadable { reason, .. } => format!("config unreadable ({reason})"),
    }
}

pub(super) fn strip_now_display(setting: &QuickSetting, value: &CurrentValue) -> String {
    match value {
        CurrentValue::Unset => setting.default_display.to_owned(),
        CurrentValue::Set(val) => val.clone(),
        CurrentValue::NotInEffect { value, .. } => format!("{value} · not in effect"),
        CurrentValue::Invalid { raw, .. } => format!("{raw} · invalid"),
        CurrentValue::Unreadable { .. } => "config unreadable".to_owned(),
    }
}

pub(super) fn details_in_use_display(setting: &QuickSetting, ignored: &IgnoredFile) -> String {
    let problem = ignored
        .invalid_key
        .map_or_else(|| "an error".to_owned(), |key| format!("an invalid {key}"));
    format!(
        "{}: {} has {problem}, so {} ignores the whole file",
        setting.default_display, ignored.file_name, ignored.reader
    )
}

pub(super) fn strip_in_use_display(setting: &QuickSetting, ignored: &IgnoredFile) -> String {
    format!(
        "in use: {} · {} is ignored until {} is fixed",
        setting.default_display,
        ignored.file_name,
        ignored.invalid_key.unwrap_or("it")
    )
}

pub(super) fn is_current_value(current: &CurrentValue, value: &QuickValue) -> bool {
    match current {
        CurrentValue::Unset => value.is_default,
        CurrentValue::Set(cur) | CurrentValue::NotInEffect { value: cur, .. } => {
            value.display == *cur
        }
        CurrentValue::Invalid { .. } | CurrentValue::Unreadable { .. } => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SettingPickerState {
    pub(super) setting: &'static QuickSetting,
    pub(super) return_mode: Mode,
    pub(super) return_input_mode: InputMode,
    pub(super) filter: String,
    pub(super) selected: Option<QuickValue>,
    pub(super) scroll: usize,
}

impl SettingPickerState {
    pub(super) fn open(
        setting: &'static QuickSetting,
        current: &CurrentValue,
        return_mode: Mode,
        return_input_mode: InputMode,
    ) -> Self {
        let selected = setting
            .values()
            .into_iter()
            .find(|val| is_current_value(current, val));
        Self {
            setting,
            return_mode,
            return_input_mode,
            filter: String::new(),
            selected,
            scroll: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SettingPickerRow {
    pub(super) value: QuickValue,
    pub(super) is_current: bool,
    pub(super) match_indices: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SettingPickerView {
    pub(super) setting: &'static QuickSetting,
    pub(super) header_label: String,
    pub(super) header_right: Option<String>,
    pub(super) total_count: usize,
    pub(super) rows: Vec<SettingPickerRow>,
    pub(super) selected: usize,
}

impl SettingPickerView {
    pub(super) fn selected_row(&self) -> Option<&SettingPickerRow> {
        self.rows.get(self.selected)
    }
}

pub(super) fn build_setting_picker_view(
    picker: &SettingPickerState,
    current: &CurrentValue,
) -> SettingPickerView {
    let all_values = picker.setting.values();
    let total_count = all_values.len();
    let filter = picker.filter.trim();
    let mut rows: Vec<SettingPickerRow> = if filter.is_empty() {
        all_values
            .into_iter()
            .map(|value| {
                let current_match = is_current_value(current, &value);
                SettingPickerRow {
                    value,
                    is_current: current_match,
                    match_indices: Vec::new(),
                }
            })
            .collect()
    } else {
        let mut scored: Vec<(Reverse<MatchClass>, Reverse<i64>, usize, SettingPickerRow)> =
            Vec::new();
        for (idx, value) in all_values.into_iter().enumerate() {
            if let Some(matched) = match_field(filter, &value.display, FieldKind::Identity) {
                let current_match = is_current_value(current, &value);
                scored.push((
                    Reverse(matched.class),
                    Reverse(matched.score),
                    idx,
                    SettingPickerRow {
                        value,
                        is_current: current_match,
                        match_indices: matched.indices,
                    },
                ));
            }
        }
        scored.sort_by_key(|(class, score, idx, _)| (*class, *score, *idx));
        scored.into_iter().map(|(_, _, _, row)| row).collect()
    };

    if picker.setting.key == "theme.display.width_percent"
        && let Some(percent) = parse_custom_width_percent(filter)
    {
        let display = format!("{percent}%");
        if !rows.iter().any(|row| row.value.display == display) {
            let value = QuickValue {
                display,
                argv: vec![
                    "config".to_owned(),
                    "set".to_owned(),
                    picker.setting.key.to_owned(),
                    percent.to_string(),
                ],
                is_default: false,
            };
            let current_match = is_current_value(current, &value);
            rows.insert(
                0,
                SettingPickerRow {
                    value,
                    is_current: current_match,
                    match_indices: Vec::new(),
                },
            );
        }
    }

    let selected = if rows.is_empty() {
        0
    } else {
        picker
            .selected
            .as_ref()
            .and_then(|target| rows.iter().position(|row| row.value == *target))
            .unwrap_or(0)
    };
    let header_right = if !filter.is_empty() && rows.len() != total_count {
        Some(format!("{} of {total_count}", rows.len()))
    } else if total_count > 10 {
        Some(total_count.to_string())
    } else {
        None
    };

    SettingPickerView {
        setting: picker.setting,
        header_label: picker.setting.label.to_uppercase(),
        header_right,
        total_count,
        rows,
        selected,
    }
}

fn parse_custom_width_percent(filter: &str) -> Option<u16> {
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digits = trimmed.strip_suffix('%').unwrap_or(trimmed);
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let percent = digits.parse::<u16>().ok()?;
    (10..=50).contains(&percent).then_some(percent)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingSettingWrite {
    pub(super) setting: &'static QuickSetting,
    pub(super) display_value: String,
    pub(super) is_unset: bool,
}

pub(super) fn reload_command_entry(catalog_order: usize) -> Entry {
    let args = vec!["reload".to_owned()];
    let row = CommandRowData {
        group: CommandGroup::Settings,
        kind: CommandRowKind::Reload,
        entry: None,
        path_display: "reload".to_owned(),
        about: "rebind open rooms now".to_owned(),
        about_prefix: None,
        base_args: args.clone(),
        missing_required: None,
        chord: Default::default(),
        run: RunKind::Act,
        danger: false,
        history_use: None,
        catalog_order,
        help_match_indices: Vec::new(),
        command_line_mode: false,
    };
    Entry {
        id: "setting:reload".to_owned(),
        label: "reload".to_owned(),
        #[cfg(test)]
        meta: String::new(),
        #[cfg(test)]
        detail: String::new(),
        group: Some(CommandGroup::Settings),
        new_row: None,
        new_section: None,
        recent_display: None,
        rowless_group: None,
        closed_session: None,
        command_muted_suffix: None,
        continue_launch: None,
        highlight: None,
        action: Some(Action {
            args,
            effect: Effect::Act,
        }),
        command_row: Some(Box::new(row)),
        key_row: None,
    }
}

pub(super) fn settings_slot_rows(
    settings: &SettingsState,
    reload_after_setting: Option<&'static str>,
) -> Vec<Entry> {
    let room_style = settings.effective_room_style();
    let mut rows =
        Vec::with_capacity(QUICK_SETTINGS.len() + usize::from(reload_after_setting.is_some()));
    for (idx, setting) in QUICK_SETTINGS.iter().enumerate() {
        let value = settings.value_of(setting.key);
        let value_display = row_value_display(setting, value, room_style);
        let row = CommandRowData {
            group: CommandGroup::Settings,
            kind: CommandRowKind::Setting(setting),
            entry: None,
            path_display: setting.label.to_owned(),
            about: value_display,
            about_prefix: None,
            base_args: vec![
                "config".to_owned(),
                "set".to_owned(),
                setting.key.to_owned(),
            ],
            missing_required: None,
            chord: Default::default(),
            run: RunKind::Act,
            danger: false,
            history_use: None,
            catalog_order: idx,
            help_match_indices: Vec::new(),
            command_line_mode: false,
        };
        rows.push(Entry {
            id: format!("setting:{}", setting.key),
            label: setting.label.to_owned(),
            #[cfg(test)]
            meta: String::new(),
            #[cfg(test)]
            detail: String::new(),
            group: Some(CommandGroup::Settings),
            new_row: None,
            new_section: None,
            recent_display: None,
            rowless_group: None,
            closed_session: None,
            command_muted_suffix: None,
            continue_launch: None,
            highlight: None,
            action: None,
            command_row: Some(Box::new(row)),
            key_row: None,
        });
        if reload_after_setting == Some(setting.key) {
            rows.push(reload_command_entry(idx + 1));
        }
    }
    rows
}
