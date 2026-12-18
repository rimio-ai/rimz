use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{
    MachineConfig, MultiplexerConfig, MuxConfig, RoomConfig, RoomStyle, TmuxConfig, ZellijConfig,
    keys::RoomKeymap,
};
use crate::disk::{atomic, lock::WorkspaceLock, paths::RuntimePaths};
use crate::ids::MuxName;

const KEYS_RECORD_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AppliedKeymap {
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keymap_name: Option<String>,
    pub room_style: RoomStyle,
    pub applied_at_ms: u64,
}

impl AppliedKeymap {
    fn from_keymap(keymap: &RoomKeymap, applied_at_ms: u64) -> Self {
        Self {
            fingerprint: keymap.fingerprint(),
            keymap_name: keymap.keymap_name().map(str::to_owned),
            room_style: keymap.room_style(),
            applied_at_ms,
        }
    }

    pub fn label(&self) -> String {
        crate::config::keys::room_keymap_label(self.room_style, self.keymap_name.as_deref())
    }

    fn holds(&self, sent: &SentKeymap) -> bool {
        self.fingerprint == sent.fingerprint
            && self.keymap_name == sent.keymap_name
            && self.room_style == sent.room_style
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomKeysRecord {
    pub applied: AppliedKeymap,
    pub sent_fingerprint: Option<String>,
    pub sent_at_ms: Option<u64>,
}

const JUST_SENT_WINDOW_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomKeysState {
    Bound,
    Pending,
    JustSent { sent_at_ms: u64, lapses_at_ms: u64 },
    NotTaken { sent_at_ms: Option<u64> },
}

impl RoomKeysRecord {
    pub fn state(&self, saved_fingerprint: &str, now_ms: u64) -> RoomKeysState {
        if self.applied.fingerprint == saved_fingerprint {
            return RoomKeysState::Bound;
        }
        if self.sent_fingerprint.as_deref() != Some(saved_fingerprint) {
            return RoomKeysState::Pending;
        }
        match self.sent_at_ms {
            Some(sent_at_ms) if now_ms.saturating_sub(sent_at_ms) < JUST_SENT_WINDOW_MS => {
                RoomKeysState::JustSent {
                    sent_at_ms,
                    lapses_at_ms: sent_at_ms.saturating_add(JUST_SENT_WINDOW_MS),
                }
            }
            sent_at_ms => RoomKeysState::NotTaken { sent_at_ms },
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct SentKeymap {
    pub(super) fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) keymap_name: Option<String>,
    pub(super) room_style: RoomStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) plugin_config: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sent_at_ms: Option<u64>,
}

impl SentKeymap {
    fn from_keymap(keymap: &RoomKeymap, plugin_config: Option<String>) -> Self {
        Self {
            fingerprint: keymap.fingerprint(),
            keymap_name: keymap.keymap_name().map(str::to_owned),
            room_style: keymap.room_style(),
            plugin_config,
            sent_at_ms: Some(crate::utils::time::unix_now_ms()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct KeysRecordFile {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) applied: Option<AppliedKeymap>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sent: Option<SentKeymap>,
}

impl Default for KeysRecordFile {
    fn default() -> Self {
        Self {
            version: KEYS_RECORD_VERSION,
            applied: None,
            sent: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppliesWhen {
    Reload,
    RoomStart,
    Attach,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSetting {
    pub key: String,
    pub configured: Option<Value>,
    pub recorded: Option<Value>,
    pub when: AppliesWhen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingSettings {
    BeforeTracking,
    Tracked(Vec<PendingSetting>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Record {
    version: u32,
    session: Option<BTreeMap<String, Value>>,
    client: Option<BTreeMap<String, Value>>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            version: 1,
            session: None,
            client: None,
        }
    }
}

fn classes(config: &MachineConfig, mux: MuxName) -> BTreeMap<&'static str, AppliesWhen> {
    use AppliesWhen::{Attach, Reload, RoomStart};
    let mut table = BTreeMap::new();
    macro_rules! classify {
        ($value:expr, $ty:ident, $prefix:literal, {$($field:ident: $when:expr),* $(,)?}) => {
            let $ty { $($field: _,)* } = $value;
            $(if let Some(when) = $when {
                table.insert(concat!($prefix, ".", stringify!($field)), when);
            })*
        };
    }
    classify!(&config.mux, MuxConfig, "mux", {
        default: None,
        status_bar: Some(if mux == MuxName::Tmux { Reload } else { RoomStart }),
    });
    classify!(&config.room, RoomConfig, "room", { style: Some(Reload) });
    classify!(&config.zellij, ZellijConfig, "zellij", {
        mouse_mode: Some(Attach),
        mouse_click_through: Some(Reload),
        advanced_mouse_actions: Some(Reload),
        mouse_hover_effects: Some(Reload),
        focus_follows_mouse: Some(Reload),
        pane_frames: Some(Reload),
        on_force_close: Some(RoomStart),
        scroll_buffer_size: Some(RoomStart),
        show_startup_tips: Some(RoomStart),
        show_release_notes: Some(RoomStart),
        copy_clipboard: Some(Reload),
        copy_on_select: Some(Reload),
        support_kitty_keyboard_protocol: Some(Attach),
        osc8_hyperlinks: Some(RoomStart),
        session_serialization: Some(RoomStart),
        disable_session_metadata: Some(RoomStart),
    });
    classify!(&config.tmux, TmuxConfig, "tmux", {
        mouse: Some(Reload), focus_events: Some(Reload), history_limit: Some(Reload),
        allow_passthrough: Some(Reload), set_clipboard: Some(Reload),
        extended_keys: Some(Reload), extended_keys_format: Some(Reload),
        escape_time_ms: Some(Reload), renumber_windows: Some(Reload),
        aggressive_resize: Some(Reload), pane_border_status: Some(Reload),
        pane_border_lines: Some(Reload),
    });
    table.insert("sidebar.focus_key", Reload);
    table.insert("sidebar.zoom_key", Reload);
    for key in [
        "keys.keymap",
        "keys.prefix",
        "keys.bind.normal",
        "keys.bind.prefix",
        "keys.bind.resize",
        "keys.bind.move",
        "keys.bind.pane",
        "keys.bind.tab",
    ] {
        table.insert(key, Reload);
    }
    table
}

impl Record {
    fn replace_session(&mut self, config: &MultiplexerConfig) {
        let mut session = option_values(&super::zellij::zellij_session_options(&config.zellij));
        session.insert(
            "mux.status_bar".into(),
            serde_json::json!(config.status_bar),
        );
        self.session = Some(session);
        self.client = None;
    }

    fn merge_live(&mut self, options: &[super::zellij::ZellijSessionOption]) {
        let Some(session) = &mut self.session else {
            return;
        };
        let table = classes(&MachineConfig::default(), MuxName::Zellij);
        session.extend(
            option_values(options)
                .into_iter()
                .filter(|(key, _)| table.get(key.as_str()) == Some(&AppliesWhen::Reload)),
        );
    }

    fn replace_client(&mut self, config: &ZellijConfig) {
        self.client = Some(option_values(&super::zellij::zellij_client_options(config)));
    }
}

fn option_values(options: &[super::zellij::ZellijSessionOption]) -> BTreeMap<String, Value> {
    options
        .iter()
        .copied()
        .map(super::zellij::ZellijSessionOption::setting)
        .filter(|(key, _)| {
            !matches!(
                *key,
                "auto_layout" | "stacked_resize" | "stacked_pane_list" | "serialize_pane_viewport"
            )
        })
        .map(|(key, value)| (format!("zellij.{key}"), value))
        .collect()
}

fn diff(record: Option<&Record>, config: &MachineConfig, mux: MuxName) -> PendingSettings {
    if mux == MuxName::Tmux {
        return PendingSettings::Tracked(Vec::new());
    }
    let Some(record) = record else {
        return PendingSettings::BeforeTracking;
    };
    let Some(session) = &record.session else {
        return PendingSettings::BeforeTracking;
    };
    let mut desired = Record::default();
    desired.replace_session(&MultiplexerConfig::from(config));
    desired.replace_client(&config.zellij);
    let mut pending = Vec::new();
    for (key, mut when) in classes(config, mux) {
        let (old, current) = if when == AppliesWhen::Attach {
            let Some(client) = &record.client else {
                continue;
            };
            (
                client.get(key),
                desired.client.as_ref().and_then(|map| map.get(key)),
            )
        } else {
            (
                session.get(key),
                desired.session.as_ref().and_then(|map| map.get(key)),
            )
        };
        if when == AppliesWhen::Reload {
            if old.is_none() || current.is_some() {
                continue;
            }
            when = AppliesWhen::RoomStart;
        }
        if old != current {
            pending.push(PendingSetting {
                key: key.into(),
                configured: if key == "zellij.mouse_mode" {
                    config.zellij.mouse_mode.map(Value::Bool)
                } else {
                    current.cloned()
                },
                recorded: old.cloned(),
                when,
            });
        }
    }
    PendingSettings::Tracked(pending)
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SettingsWriteErr {
    #[error(transparent)]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error(transparent)]
    Atomic(#[from] atomic::AtomicErr),
}

fn read(runtime: &RuntimePaths) -> Option<Record> {
    let bytes = std::fs::read(runtime.lane_path("room-settings.json")).ok()?;
    serde_json::from_slice::<Record>(&bytes)
        .ok()
        .filter(|record| record.version == 1)
}

fn update(
    runtime: &RuntimePaths,
    change: impl FnOnce(&mut Record) -> bool,
) -> Result<(), SettingsWriteErr> {
    let _lock = WorkspaceLock::acquire(&runtime.lock_path("room-settings.lock"))?;
    let mut record = read(runtime).unwrap_or_default();
    if change(&mut record) {
        atomic::write_temp_then_rename_cache(&runtime.lane_path("room-settings.json"), &record)?;
    }
    Ok(())
}

pub(super) fn record_birth(
    runtime: &RuntimePaths,
    config: &MultiplexerConfig,
) -> Result<(), SettingsWriteErr> {
    update(runtime, |record| {
        record.replace_session(config);
        true
    })
}

pub(super) fn record_live(
    runtime: &RuntimePaths,
    options: &[super::zellij::ZellijSessionOption],
) -> Result<(), SettingsWriteErr> {
    update(runtime, |record| {
        if record.session.is_none() {
            return false;
        }
        record.merge_live(options);
        true
    })
}

pub(crate) fn record_attach(
    runtime: &RuntimePaths,
    config: &ZellijConfig,
) -> Result<(), SettingsWriteErr> {
    update(runtime, |record| {
        record.replace_client(config);
        true
    })
}

pub(crate) fn pending(
    runtime: &RuntimePaths,
    config: &MachineConfig,
    mux: MuxName,
) -> PendingSettings {
    diff(read(runtime).as_ref(), config, mux)
}

fn keys_paths(runtime: &RuntimePaths, mux: MuxName) -> (PathBuf, PathBuf) {
    match mux {
        MuxName::Tmux => (runtime.tmux_keys_path(), runtime.tmux_keys_lock()),
        MuxName::Zellij => (
            runtime.lane_path("applied-keys.json"),
            runtime.lock_path("applied-keys.lock"),
        ),
    }
}

pub(super) fn read_keys_file(path: &std::path::Path) -> Option<KeysRecordFile> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<KeysRecordFile>(&bytes)
        .ok()
        .filter(|record| record.version == KEYS_RECORD_VERSION)
}

fn update_keys_file(
    runtime: &RuntimePaths,
    mux: MuxName,
    change: impl FnOnce(&mut KeysRecordFile) -> bool,
) -> Result<bool, SettingsWriteErr> {
    let (path, lock) = keys_paths(runtime, mux);
    let _lock = WorkspaceLock::acquire(&lock)?;
    let mut record = read_keys_file(&path).unwrap_or_default();
    if change(&mut record) {
        atomic::write_temp_then_rename_cache(&path, &record)?;
        return Ok(true);
    }
    Ok(false)
}

fn zellij_promotion(
    record: &KeysRecordFile,
    plugin_config: &str,
    applied_at_ms: u64,
) -> Option<AppliedKeymap> {
    let sent = record
        .sent
        .as_ref()
        .filter(|sent| sent.plugin_config.as_deref() == Some(plugin_config))?;
    if record
        .applied
        .as_ref()
        .is_some_and(|applied| applied.holds(sent))
    {
        return None;
    }
    Some(AppliedKeymap {
        fingerprint: sent.fingerprint.clone(),
        keymap_name: sent.keymap_name.clone(),
        room_style: sent.room_style,
        applied_at_ms,
    })
}

pub fn applied_keys(runtime: &RuntimePaths, mux: MuxName) -> Option<RoomKeysRecord> {
    let (path, _) = keys_paths(runtime, mux);
    let file = read_keys_file(&path)?;
    let (sent_fingerprint, sent_at_ms) = file.sent.map_or((None, None), |sent| {
        (Some(sent.fingerprint), sent.sent_at_ms)
    });
    Some(RoomKeysRecord {
        applied: file.applied?,
        sent_fingerprint,
        sent_at_ms,
    })
}

fn record_keys_sent(
    runtime: &RuntimePaths,
    mux: MuxName,
    keymap: &RoomKeymap,
    plugin_config: Option<String>,
) -> Result<(), SettingsWriteErr> {
    let next = SentKeymap::from_keymap(keymap, plugin_config);
    update_keys_file(runtime, mux, |record| {
        if record.sent.as_ref() == Some(&next) {
            return false;
        }
        record.sent = Some(next);
        true
    })
    .map(|_| ())
}

pub(super) fn apply_tmux_keys<T, E>(
    runtime: &RuntimePaths,
    keymap: &RoomKeymap,
    apply: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    if let Err(err) = record_keys_sent(runtime, MuxName::Tmux, keymap, None) {
        tracing::debug!(error = %err, "recording sent room keymap failed");
    }
    let result = apply();
    if result.is_ok()
        && let Err(err) = update_keys_file(runtime, MuxName::Tmux, |record| {
            record.sent = Some(SentKeymap::from_keymap(keymap, None));
            record.applied = Some(AppliedKeymap::from_keymap(
                keymap,
                crate::utils::time::unix_now_ms(),
            ));
            true
        })
    {
        tracing::debug!(error = %err, "recording applied room keymap failed");
    }
    result
}

pub(crate) fn record_zellij_keys_sent(
    runtime: &RuntimePaths,
    keymap: &RoomKeymap,
    plugin_config: &str,
) -> Result<(), SettingsWriteErr> {
    let (path, lock) = keys_paths(runtime, MuxName::Zellij);
    let _lock = WorkspaceLock::acquire(&lock)?;
    let next = SentKeymap::from_keymap(keymap, Some(plugin_config.to_owned()));
    let mut record = read_keys_file(&path).unwrap_or_default();
    let settled = record.applied.as_ref().is_some_and(|applied| {
        applied.holds(&next)
            && record
                .sent
                .as_ref()
                .is_some_and(|sent| applied.holds(sent) && sent.plugin_config == next.plugin_config)
    });
    if settled {
        return Ok(());
    }
    record.sent = Some(next);
    atomic::write_temp_then_rename_cache(&path, &record)?;
    Ok(())
}

pub(crate) fn promote_zellij_keys(
    runtime: &RuntimePaths,
    plugin_config: &str,
    applied_at_ms: u64,
) -> Result<bool, SettingsWriteErr> {
    let (path, lock) = keys_paths(runtime, MuxName::Zellij);
    if read_keys_file(&path)
        .and_then(|record| zellij_promotion(&record, plugin_config, applied_at_ms))
        .is_none()
    {
        return Ok(false);
    }
    let _lock = WorkspaceLock::acquire(&lock)?;
    let Some(mut record) = read_keys_file(&path) else {
        return Ok(false);
    };
    let Some(applied) = zellij_promotion(&record, plugin_config, applied_at_ms) else {
        return Ok(false);
    };
    record.applied = Some(applied);
    atomic::write_temp_then_rename_cache(&path, &record)?;
    Ok(true)
}

pub(super) fn clear_zellij_keys(runtime: &RuntimePaths) -> Result<(), SettingsWriteErr> {
    let (path, lock) = keys_paths(runtime, MuxName::Zellij);
    let _lock = WorkspaceLock::acquire(&lock)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(SettingsWriteErr::Atomic(atomic::AtomicErr::Io {
            path,
            source,
        })),
    }
}

#[cfg(test)]
mod tests;
