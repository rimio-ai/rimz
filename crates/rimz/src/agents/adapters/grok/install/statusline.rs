//! Marker-free, comment-preserving TOML `[ui.status_line]` ownership for Grok Build.
//!
//! Mirrors `crates/rimz/src/agents/adapters/owned_statusline.rs` on a `toml_edit::DocumentMut`
//! without writing any RimZ marker key into Grok's `config.toml`:
//! - Installed means `type = "command"` with Grok's exact RimZ command, or a non-disabled
//!   user mode such as `builtin` left untouched (`CommandMode` semantics).
//! - Owned means `type` is `"command"`, absent, or disabled and `command` contains RimZ's
//!   marker. A leftover RimZ `command` under a non-command, non-disabled `type` stays untouched
//!   on install and preview, but counts as an artifact and is replaced or removed on uninstall.
//! - Any displaced `[ui.status_line]` table lives in a mode-`0600` TOML record holding only
//!   `[ui.status_line]`, so uninstall restores a newline-terminated, LF config exactly (a
//!   missing trailing newline is added and line endings come back LF).

use std::path::Path;

use toml_edit::{DocumentMut, InlineTable, Item, Table, TableLike, Value};

use crate::agents::{
    AgentErr, HookInstallFilePreview, Result, StatusLineChange, provider_file, read_optional_file,
    settings_json,
};

const AGENT: &str = "grok";
const UI_KEY: &str = "ui";
const STATUS_LINE_KEY: &str = "status_line";
const RETAINED_KEYS: [&str; 2] = ["padding", "refresh_interval"];
const DISABLED_TYPES: [&str; 4] = ["disabled", "off", "none", "hidden"];

pub(super) struct OwnedTomlStatusLine {
    pub(super) command: &'static str,
    pub(super) marker: &'static str,
}

/// Planned `[ui.status_line]` edit within a shared `config.toml` document.
pub(super) struct StatusLineDocPlan {
    pub(super) changed: bool,
    pub(super) state: StateChange,
    pub(super) change: Option<StatusLineChange>,
}

/// Validated strip decision for `[ui.status_line]`, loaded before any file write.
pub(super) enum StatusLineStrip {
    None,
    Restore(TomlTableEntry),
    Remove,
    CleanLeftoverCommand(Option<String>),
}

/// Lifecycle transition for a displaced-table TOML record.
pub(super) enum StateChange {
    /// RimZ's own table, a leftover RimZ `command` under another mode, or nothing recorded:
    /// keep the record as it stands.
    Keep,
    /// Displaced user table: write it to the record before mutating `config.toml`.
    Write(String),
    /// No RimZ artifact remains: drop a stale record.
    Remove,
}

enum TableMode {
    Owned { exact_installed: bool },
    Disabled,
    UserCommand { command: Option<String> },
    OtherMode { leftover_marker_command: bool },
}

impl TableMode {
    fn is_owned(&self) -> bool {
        matches!(self, Self::Owned { .. })
    }

    fn has_artifact(&self) -> bool {
        matches!(
            self,
            Self::Owned { .. }
                | Self::OtherMode {
                    leftover_marker_command: true
                }
        )
    }
}

pub(super) enum TomlTableEntry {
    Table(Table),
    Inline(InlineTable),
}

impl TomlTableEntry {
    pub(super) fn from_item(item: &Item) -> Option<Self> {
        match item {
            Item::Table(table) => Some(Self::Table(table.clone())),
            Item::Value(Value::InlineTable(inline)) => Some(Self::Inline(inline.clone())),
            _ => None,
        }
    }

    pub(super) fn as_table_like(&self) -> &dyn TableLike {
        match self {
            Self::Table(table) => table,
            Self::Inline(inline) => inline,
        }
    }

    pub(super) fn into_table(self) -> Table {
        match self {
            Self::Table(table) => table,
            Self::Inline(inline) => inline.into_table(),
        }
    }

    pub(super) fn into_inline_table(self) -> InlineTable {
        match self {
            Self::Table(table) => table.into_inline_table(),
            Self::Inline(inline) => inline,
        }
    }
}

impl OwnedTomlStatusLine {
    /// Plan `[ui.status_line]` edits in `doc` and record changes without touching disk.
    pub(super) fn plan_in_doc(
        &self,
        config_path: &Path,
        state_path: &Path,
        doc: &mut DocumentMut,
    ) -> Result<StatusLineDocPlan> {
        let existing = match inspect_status_line(config_path, doc)? {
            Some(table) => {
                let mode = self.classify_table(config_path, table.as_table_like())?;
                Some((table, mode))
            }
            None => None,
        };

        let keeps_record = existing
            .as_ref()
            .is_some_and(|(_, mode)| mode.has_artifact());
        let (change, displaced_record, changed) = match existing {
            None => {
                self.insert_fresh(doc);
                (Some(StatusLineChange::Added), None, true)
            }
            Some((table, TableMode::Disabled)) => {
                let record = render_nested_record(UI_KEY, STATUS_LINE_KEY, &table);
                self.replace_existing(doc, false);
                (Some(StatusLineChange::Added), Some(record), true)
            }
            Some((table, TableMode::UserCommand { command })) => {
                let record = render_nested_record(UI_KEY, STATUS_LINE_KEY, &table);
                let change = match command.filter(|cmd| !cmd.is_empty()) {
                    Some(original) => StatusLineChange::Wrapping { original },
                    None => StatusLineChange::Added,
                };
                self.replace_existing(doc, true);
                (Some(change), Some(record), true)
            }
            Some((table, TableMode::Owned { .. })) => {
                let changed = self.apply_owned_update(doc, &table);
                (Some(StatusLineChange::Unchanged), None, changed)
            }
            Some((_, TableMode::OtherMode { .. })) => (None, None, false),
        };

        let state = if let Some(record) = displaced_record {
            StateChange::Write(record)
        } else if !keeps_record && settings_json::read_optional_bytes(AGENT, state_path)?.is_some()
        {
            StateChange::Remove
        } else {
            StateChange::Keep
        };

        Ok(StatusLineDocPlan {
            changed,
            state,
            change,
        })
    }

    pub(super) fn installed_or_satisfied_at(&self, config_path: &Path) -> bool {
        self.read_classified(config_path)
            .is_some_and(|(_, _, mode)| {
                matches!(
                    mode,
                    TableMode::Owned {
                        exact_installed: true
                    } | TableMode::OtherMode { .. }
                )
            })
    }

    pub(super) fn artifact_at(&self, config_path: &Path) -> bool {
        self.read_classified(config_path)
            .is_some_and(|(_, _, mode)| mode.has_artifact())
    }

    pub(super) fn outdated_at(&self, config_path: &Path) -> bool {
        self.read_classified(config_path)
            .is_some_and(|(doc, existing, mode)| {
                mode.is_owned() && self.owned_differs(&doc, &existing)
            })
    }

    /// Return the wrapped user command from `state_path` only when the displaced
    /// table has `type = "command"`, a non-empty `command`, and no RimZ marker.
    pub(super) fn wrapped_command_at(&self, state_path: &Path) -> Option<String> {
        let saved = read_nested_record(state_path, UI_KEY, STATUS_LINE_KEY).ok()??;
        let table = saved.as_table_like();
        if table.get("type").and_then(Item::as_str) != Some("command") {
            return None;
        }
        table
            .get("command")
            .and_then(Item::as_str)
            .filter(|cmd| !cmd.is_empty() && !cmd.contains(self.marker))
            .map(ToOwned::to_owned)
    }

    /// Inspect `doc` and validate `state_path` before mutating any file on uninstall.
    pub(super) fn prepare_strip(
        &self,
        config_path: &Path,
        state_path: &Path,
        doc: &DocumentMut,
    ) -> Result<StatusLineStrip> {
        let Some(existing) = inspect_status_line(config_path, doc)? else {
            return Ok(StatusLineStrip::None);
        };
        match self.classify_table(config_path, existing.as_table_like())? {
            TableMode::Owned { .. } => {
                match read_nested_record(state_path, UI_KEY, STATUS_LINE_KEY)? {
                    Some(restored) => Ok(StatusLineStrip::Restore(restored)),
                    None => Ok(StatusLineStrip::Remove),
                }
            }
            TableMode::OtherMode {
                leftover_marker_command: true,
            } => {
                let replacement = read_nested_record(state_path, UI_KEY, STATUS_LINE_KEY)?
                    .as_ref()
                    .and_then(|saved| saved.as_table_like().get("command"))
                    .and_then(Item::as_str)
                    .filter(|cmd| !cmd.contains(self.marker))
                    .map(ToOwned::to_owned);
                Ok(StatusLineStrip::CleanLeftoverCommand(replacement))
            }
            TableMode::Disabled
            | TableMode::UserCommand { .. }
            | TableMode::OtherMode {
                leftover_marker_command: false,
            } => Ok(StatusLineStrip::None),
        }
    }

    pub(super) fn apply_strip(&self, doc: &mut DocumentMut, strip: StatusLineStrip) -> bool {
        match strip {
            StatusLineStrip::None => false,
            StatusLineStrip::Restore(restored) => {
                restore_nested_table(doc, UI_KEY, STATUS_LINE_KEY, restored);
                true
            }
            StatusLineStrip::Remove => {
                remove_nested_table(doc, UI_KEY, STATUS_LINE_KEY);
                true
            }
            StatusLineStrip::CleanLeftoverCommand(replacement) => {
                clean_leftover_command(doc, replacement.as_deref());
                true
            }
        }
    }

    fn read_classified(
        &self,
        config_path: &Path,
    ) -> Option<(DocumentMut, TomlTableEntry, TableMode)> {
        let text = read_optional_file(AGENT, config_path).ok()??;
        let doc = parse_doc(config_path, &text).ok()?;
        let table = inspect_status_line(config_path, &doc).ok()??;
        let mode = self
            .classify_table(config_path, table.as_table_like())
            .ok()?;
        Some((doc, table, mode))
    }

    fn owned_differs(&self, doc: &DocumentMut, existing: &TomlTableEntry) -> bool {
        let mut candidate_doc = doc.clone();
        let Some(candidate) = self.replace_existing(&mut candidate_doc, true) else {
            return false;
        };
        !tables_semantically_equal_at(UI_KEY, STATUS_LINE_KEY, existing, &candidate)
    }

    fn apply_owned_update(&self, doc: &mut DocumentMut, existing: &TomlTableEntry) -> bool {
        if !self.owned_differs(doc, existing) {
            return false;
        }
        self.replace_existing(doc, true).is_some()
    }

    fn classify_table(&self, path: &Path, table: &dyn TableLike) -> Result<TableMode> {
        let type_str = match table.get("type") {
            None => None,
            Some(item) => match item.as_str() {
                Some(kind) => Some(kind),
                None => {
                    return Err(AgentErr::Install {
                        agent: AGENT,
                        reason: format!(
                            "expected `ui.status_line.type` in {} to be a string; found {}",
                            path.display(),
                            item_type_name(item),
                        ),
                    });
                }
            },
        };
        let command = table.get("command").and_then(Item::as_str);
        let has_marker = command.is_some_and(|cmd| cmd.contains(self.marker));
        match type_str {
            Some("command") if has_marker => Ok(TableMode::Owned {
                exact_installed: command == Some(self.command),
            }),
            Some("command") => Ok(TableMode::UserCommand {
                command: command.map(ToOwned::to_owned),
            }),
            Some(kind) if !DISABLED_TYPES.contains(&kind) => Ok(TableMode::OtherMode {
                leftover_marker_command: has_marker,
            }),
            _ if has_marker => Ok(TableMode::Owned {
                exact_installed: false,
            }),
            _ => Ok(TableMode::Disabled),
        }
    }

    fn insert_fresh(&self, doc: &mut DocumentMut) {
        let prefix = new_table_prefix(doc);
        if let Some(Item::Value(Value::InlineTable(ui_inline))) = doc.get_mut(UI_KEY) {
            let mut sl = InlineTable::new();
            sl.insert("type", Value::from("command"));
            sl.insert("command", Value::from(self.command));
            sl.fmt();
            ui_inline.insert(STATUS_LINE_KEY, Value::InlineTable(sl));
            if let Some(mut key) = ui_inline.key_mut(STATUS_LINE_KEY) {
                key.leaf_decor_mut().set_prefix(" ");
            }
            if let Some(val) = ui_inline.get_mut(STATUS_LINE_KEY) {
                val.decor_mut().set_prefix(" ");
                val.decor_mut().set_suffix(" ");
            }
            return;
        }

        let mut sl = Table::new();
        sl.set_position(Some(isize::MAX));
        sl.decor_mut().set_prefix(prefix);
        sl.insert("type", toml_edit::value("command"));
        sl.insert("command", toml_edit::value(self.command));

        if let Some(Item::Table(ui)) = doc.get_mut(UI_KEY) {
            ui.insert(STATUS_LINE_KEY, Item::Table(sl));
        } else {
            let mut ui = Table::new();
            ui.set_implicit(true);
            ui.insert(STATUS_LINE_KEY, Item::Table(sl));
            doc.insert(UI_KEY, Item::Table(ui));
        }
    }

    fn replace_existing(
        &self,
        doc: &mut DocumentMut,
        retain_options: bool,
    ) -> Option<TomlTableEntry> {
        let ui = doc.get_mut(UI_KEY)?.as_table_like_mut()?;
        let retained: Vec<(&'static str, Value)> = if retain_options {
            ui.get(STATUS_LINE_KEY)
                .and_then(Item::as_table_like)
                .map(|table| {
                    RETAINED_KEYS
                        .iter()
                        .filter_map(|key| {
                            let mut val = table.get(key)?.as_value()?.clone();
                            val.decor_mut().clear();
                            Some((*key, val))
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        match ui.get_mut(STATUS_LINE_KEY)? {
            Item::Table(table) => {
                table.clear();
                table.insert("type", toml_edit::value("command"));
                table.insert("command", toml_edit::value(self.command));
                for (key, val) in retained {
                    table.insert(key, Item::Value(val));
                }
                Some(TomlTableEntry::Table(table.clone()))
            }
            Item::Value(Value::InlineTable(inline)) => {
                let outer_decor = inline.decor().clone();
                let mut replacement = InlineTable::new();
                replacement.insert("type", Value::from("command"));
                replacement.insert("command", Value::from(self.command));
                for (key, val) in retained {
                    replacement.insert(key, val);
                }
                replacement.fmt();
                *replacement.decor_mut() = outer_decor;
                *inline = replacement;
                Some(TomlTableEntry::Inline(inline.clone()))
            }
            _ => None,
        }
    }
}

pub(super) fn apply_state(state_path: &Path, change: &StateChange) -> Result<()> {
    match change {
        StateChange::Keep => Ok(()),
        StateChange::Write(text) => {
            provider_file::write_bytes_mode(state_path, text.as_bytes(), 0o600)?;
            Ok(())
        }
        StateChange::Remove => remove_state(state_path),
    }
}

pub(super) fn state_preview(
    state_path: &Path,
    change: &StateChange,
) -> Result<Option<HookInstallFilePreview>> {
    let candidate = match change {
        StateChange::Keep => return Ok(None),
        StateChange::Write(text) => text.clone(),
        StateChange::Remove => String::new(),
    };
    let original = read_optional_file(AGENT, state_path)?;
    Ok(Some(HookInstallFilePreview {
        path: state_path.to_path_buf(),
        existed: original.is_some(),
        original,
        candidate,
    }))
}

pub(super) fn remove_state(state_path: &Path) -> Result<()> {
    provider_file::remove_file(state_path)?;
    Ok(())
}

pub(super) fn parse_doc(path: &Path, text: &str) -> Result<DocumentMut> {
    text.parse::<DocumentMut>()
        .map_err(|source| AgentErr::InstallParse {
            agent: AGENT,
            path: path.to_path_buf(),
            source: Box::new(source),
        })
}

fn inspect_status_line(path: &Path, doc: &DocumentMut) -> Result<Option<TomlTableEntry>> {
    inspect_nested_table(path, doc, UI_KEY, STATUS_LINE_KEY)
}

pub(super) fn inspect_nested_table(
    path: &Path,
    doc: &DocumentMut,
    parent_key: &str,
    child_key: &str,
) -> Result<Option<TomlTableEntry>> {
    let Some(parent) = doc.get(parent_key) else {
        return Ok(None);
    };
    let Some(parent_table) = parent.as_table_like() else {
        return Err(AgentErr::Install {
            agent: AGENT,
            reason: format!(
                "expected `{parent_key}` in {} to be a TOML table; found {}",
                path.display(),
                item_type_name(parent),
            ),
        });
    };
    let Some(child) = parent_table.get(child_key) else {
        return Ok(None);
    };
    let Some(table) = TomlTableEntry::from_item(child) else {
        return Err(AgentErr::Install {
            agent: AGENT,
            reason: format!(
                "expected `{parent_key}.{child_key}` in {} to be a TOML table; found {}",
                path.display(),
                item_type_name(child),
            ),
        });
    };
    Ok(Some(table))
}

pub(super) fn item_type_name(item: &Item) -> &'static str {
    match item {
        Item::None => "none",
        Item::Table(_) => "table",
        Item::ArrayOfTables(_) => "array of tables",
        Item::Value(value) => match value {
            Value::String(_) => "string",
            Value::Integer(_) => "integer",
            Value::Float(_) => "float",
            Value::Boolean(_) => "boolean",
            Value::Datetime(_) => "datetime",
            Value::Array(_) => "array",
            Value::InlineTable(_) => "inline table",
        },
    }
}

pub(super) fn new_table_prefix(doc: &DocumentMut) -> &'static str {
    let rendered = doc.to_string();
    if rendered.is_empty() || rendered.ends_with("\n\n") {
        ""
    } else if rendered.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    }
}

pub(super) fn render_nested_record(
    parent_key: &str,
    child_key: &str,
    table: &TomlTableEntry,
) -> String {
    let mut record = DocumentMut::new();
    match table {
        TomlTableEntry::Table(table) => {
            let mut saved = table.clone();
            saved.set_position(None);
            saved.decor_mut().set_prefix("");
            saved.decor_mut().set_suffix("");
            let mut parent = Table::new();
            if saved.is_dotted() {
                parent.set_dotted(true);
            } else {
                parent.set_implicit(true);
            }
            parent.insert(child_key, Item::Table(saved));
            record.insert(parent_key, Item::Table(parent));
        }
        TomlTableEntry::Inline(inline) => {
            let mut saved = inline.clone();
            saved.decor_mut().set_prefix(" ");
            saved.decor_mut().set_suffix("");
            let mut parent = Table::new();
            parent.insert(child_key, Item::Value(Value::InlineTable(saved)));
            record.insert(parent_key, Item::Table(parent));
        }
    }
    record.to_string()
}

pub(super) fn read_nested_record(
    state_path: &Path,
    parent_key: &str,
    child_key: &str,
) -> Result<Option<TomlTableEntry>> {
    let Some(text) = read_optional_file(AGENT, state_path)? else {
        return Ok(None);
    };
    let doc = parse_doc(state_path, &text)?;
    let invalid = || AgentErr::Install {
        agent: AGENT,
        reason: format!(
            "expected {} to contain only a `[{parent_key}.{child_key}]` table",
            state_path.display()
        ),
    };
    if doc.len() != 1 {
        return Err(invalid());
    }
    let Some(parent_table) = doc.get(parent_key).and_then(Item::as_table_like) else {
        return Err(invalid());
    };
    if parent_table.len() != 1 {
        return Err(invalid());
    }
    let Some(child) = parent_table
        .get(child_key)
        .and_then(TomlTableEntry::from_item)
    else {
        return Err(invalid());
    };
    Ok(Some(child))
}

pub(super) fn tables_semantically_equal_at(
    parent_key: &str,
    child_key: &str,
    left: &TomlTableEntry,
    right: &TomlTableEntry,
) -> bool {
    let left_val =
        toml::from_str::<toml::Value>(&render_nested_record(parent_key, child_key, left)).ok();
    let right_val =
        toml::from_str::<toml::Value>(&render_nested_record(parent_key, child_key, right)).ok();
    left_val.is_some() && left_val == right_val
}

fn set_table_positions(table: &mut Table, position: Option<isize>) {
    table.set_position(position);
    for (_, item) in table.iter_mut() {
        if let Item::Table(sub) = item {
            set_table_positions(sub, position);
        }
    }
}

pub(super) fn restore_nested_table(
    doc: &mut DocumentMut,
    parent_key: &str,
    child_key: &str,
    restored: TomlTableEntry,
) {
    let Some(current) = doc
        .get_mut(parent_key)
        .and_then(Item::as_table_like_mut)
        .and_then(|parent| parent.get_mut(child_key))
    else {
        return;
    };
    match current {
        Item::Table(cur) => {
            let mut table = restored.into_table();
            set_table_positions(&mut table, cur.position());
            table.set_dotted(cur.is_dotted());
            *table.decor_mut() = cur.decor().clone();
            *cur = table;
        }
        Item::Value(Value::InlineTable(cur)) => {
            let mut inline = restored.into_inline_table();
            *inline.decor_mut() = cur.decor().clone();
            *cur = inline;
        }
        _ => {}
    }
}

pub(super) fn remove_nested_table(doc: &mut DocumentMut, parent_key: &str, child_key: &str) {
    let remove_parent = match doc.get_mut(parent_key) {
        Some(Item::Table(parent_table)) => {
            parent_table.remove(child_key);
            parent_table.is_empty() && parent_table.is_implicit()
        }
        Some(Item::Value(Value::InlineTable(parent_inline))) => {
            parent_inline.remove(child_key);
            false
        }
        _ => false,
    };
    if remove_parent {
        doc.remove(parent_key);
    }
}

fn clean_leftover_command(doc: &mut DocumentMut, replacement: Option<&str>) {
    let Some(table) = doc
        .get_mut(UI_KEY)
        .and_then(Item::as_table_like_mut)
        .and_then(|ui| ui.get_mut(STATUS_LINE_KEY))
        .and_then(Item::as_table_like_mut)
    else {
        return;
    };
    let Some(command) = replacement else {
        table.remove("command");
        return;
    };
    if let Some(value) = table.get_mut("command").and_then(Item::as_value_mut) {
        let decor = value.decor().clone();
        *value = Value::from(command);
        *value.decor_mut() = decor;
    }
}
