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

/// Planned `config.toml` and displaced-record changes produced before any file write.
pub(super) struct StatusLinePlan {
    pub(super) original_text: Option<String>,
    pub(super) write: Option<String>,
    pub(super) state: StateChange,
    pub(super) change: Option<StatusLineChange>,
}

/// Lifecycle transition for the displaced-statusline TOML record.
pub(super) enum StateChange {
    /// RimZ's own statusline, a leftover RimZ `command` under another mode, or nothing recorded:
    /// keep the record as it stands.
    Keep,
    /// Displaced `[ui.status_line]` table: write it to the record before mutating `config.toml`.
    Write(String),
    /// No RimZ statusline artifact (deleted or switched to a plain non-command mode): drop a
    /// stale record.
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

enum StatusLineTable {
    Table(Table),
    Inline(InlineTable),
}

impl StatusLineTable {
    fn from_item(item: &Item) -> Option<Self> {
        match item {
            Item::Table(table) => Some(Self::Table(table.clone())),
            Item::Value(Value::InlineTable(inline)) => Some(Self::Inline(inline.clone())),
            _ => None,
        }
    }

    fn as_table_like(&self) -> &dyn TableLike {
        match self {
            Self::Table(table) => table,
            Self::Inline(inline) => inline,
        }
    }

    fn into_table(self) -> Table {
        match self {
            Self::Table(table) => table,
            Self::Inline(inline) => inline.into_table(),
        }
    }

    fn into_inline_table(self) -> InlineTable {
        match self {
            Self::Table(table) => table.into_inline_table(),
            Self::Inline(inline) => inline,
        }
    }
}

impl OwnedTomlStatusLine {
    /// Plan `config.toml` and record edits without touching either file.
    pub(super) fn plan(&self, config_path: &Path, state_path: &Path) -> Result<StatusLinePlan> {
        let original_text = read_optional_file(AGENT, config_path)?;
        let mut doc = parse_doc(config_path, original_text.as_deref().unwrap_or(""))?;
        let existing = match inspect_status_line(config_path, &doc)? {
            Some(table) => {
                let mode = self.classify_table(config_path, table.as_table_like())?;
                Some((table, mode))
            }
            None => None,
        };

        let keeps_record = existing
            .as_ref()
            .is_some_and(|(_, mode)| mode.has_artifact());
        let (change, displaced_record, write) = match existing {
            None => {
                self.insert_fresh(&mut doc);
                (Some(StatusLineChange::Added), None, Some(doc.to_string()))
            }
            Some((table, TableMode::Disabled)) => {
                let record = render_record(&table);
                self.replace_existing(&mut doc, false);
                (
                    Some(StatusLineChange::Added),
                    Some(record),
                    Some(doc.to_string()),
                )
            }
            Some((table, TableMode::UserCommand { command })) => {
                let record = render_record(&table);
                let change = match command.filter(|cmd| !cmd.is_empty()) {
                    Some(original) => StatusLineChange::Wrapping { original },
                    None => StatusLineChange::Added,
                };
                self.replace_existing(&mut doc, true);
                (Some(change), Some(record), Some(doc.to_string()))
            }
            Some((table, TableMode::Owned { .. })) => {
                let write = self.owned_write(&doc, &table);
                (Some(StatusLineChange::Unchanged), None, write)
            }
            Some((_, TableMode::OtherMode { .. })) => (None, None, None),
        };

        let state = if let Some(record) = displaced_record {
            StateChange::Write(record)
        } else if !keeps_record && settings_json::read_optional_bytes(AGENT, state_path)?.is_some()
        {
            StateChange::Remove
        } else {
            StateChange::Keep
        };

        Ok(StatusLinePlan {
            original_text,
            write,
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
                mode.is_owned() && self.owned_write(&doc, &existing).is_some()
            })
    }

    /// Return the wrapped user command from `state_path` only when the displaced
    /// table has `type = "command"`, a non-empty `command`, and no RimZ marker.
    pub(super) fn wrapped_command_at(&self, state_path: &Path) -> Option<String> {
        let saved = self.read_state(state_path).ok()??;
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

    /// Strip an owned `[ui.status_line]` in `config_path`: restore from `state_path`
    /// if present, otherwise remove the table and any implicit `[ui]` table left empty.
    /// For a non-command `type` carrying a leftover RimZ `command`, replace that key
    /// with the record's command when present or remove the key without changing `type`.
    /// Returns whether `config_path` was modified.
    pub(super) fn strip(&self, config_path: &Path, state_path: &Path) -> Result<bool> {
        let Some(original_text) = read_optional_file(AGENT, config_path)? else {
            return Ok(false);
        };
        let mut doc = parse_doc(config_path, &original_text)?;
        let Some(existing) = inspect_status_line(config_path, &doc)? else {
            return Ok(false);
        };
        match self.classify_table(config_path, existing.as_table_like())? {
            TableMode::Owned { .. } => {
                if let Some(restored) = self.read_state(state_path)? {
                    restore_status_line(&mut doc, restored);
                } else {
                    remove_status_line(&mut doc);
                }
            }
            TableMode::OtherMode {
                leftover_marker_command: true,
            } => {
                let replacement = self
                    .read_state(state_path)?
                    .as_ref()
                    .and_then(|saved| saved.as_table_like().get("command"))
                    .and_then(Item::as_str)
                    .filter(|cmd| !cmd.contains(self.marker))
                    .map(ToOwned::to_owned);
                clean_leftover_command(&mut doc, replacement.as_deref());
            }
            TableMode::Disabled
            | TableMode::UserCommand { .. }
            | TableMode::OtherMode {
                leftover_marker_command: false,
            } => return Ok(false),
        }
        provider_file::write_bytes(config_path, doc.to_string().as_bytes())?;
        Ok(true)
    }

    pub(super) fn apply_state(&self, state_path: &Path, change: &StateChange) -> Result<()> {
        match change {
            StateChange::Keep => Ok(()),
            StateChange::Write(text) => {
                provider_file::write_bytes_mode(state_path, text.as_bytes(), 0o600)?;
                Ok(())
            }
            StateChange::Remove => self.remove_state(state_path),
        }
    }

    pub(super) fn state_preview(
        &self,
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

    pub(super) fn remove_state(&self, state_path: &Path) -> Result<()> {
        provider_file::remove_file(state_path)?;
        Ok(())
    }

    fn read_classified(
        &self,
        config_path: &Path,
    ) -> Option<(DocumentMut, StatusLineTable, TableMode)> {
        let text = read_optional_file(AGENT, config_path).ok()??;
        let doc = parse_doc(config_path, &text).ok()?;
        let table = inspect_status_line(config_path, &doc).ok()??;
        let mode = self
            .classify_table(config_path, table.as_table_like())
            .ok()?;
        Some((doc, table, mode))
    }

    fn owned_write(&self, doc: &DocumentMut, existing: &StatusLineTable) -> Option<String> {
        let mut candidate_doc = doc.clone();
        let candidate = self.replace_existing(&mut candidate_doc, true)?;
        (!tables_semantically_equal(existing, &candidate)).then(|| candidate_doc.to_string())
    }

    fn read_state(&self, state_path: &Path) -> Result<Option<StatusLineTable>> {
        let Some(text) = read_optional_file(AGENT, state_path)? else {
            return Ok(None);
        };
        let doc = parse_doc(state_path, &text)?;
        let invalid = || AgentErr::Install {
            agent: AGENT,
            reason: format!(
                "expected {} to contain only a `[ui.status_line]` table",
                state_path.display()
            ),
        };
        if doc.len() != 1 {
            return Err(invalid());
        }
        let Some(ui_table) = doc.get(UI_KEY).and_then(Item::as_table_like) else {
            return Err(invalid());
        };
        if ui_table.len() != 1 {
            return Err(invalid());
        }
        let Some(sl) = ui_table
            .get(STATUS_LINE_KEY)
            .and_then(StatusLineTable::from_item)
        else {
            return Err(invalid());
        };
        Ok(Some(sl))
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
    ) -> Option<StatusLineTable> {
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
                Some(StatusLineTable::Table(table.clone()))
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
                Some(StatusLineTable::Inline(inline.clone()))
            }
            _ => None,
        }
    }
}

fn parse_doc(path: &Path, text: &str) -> Result<DocumentMut> {
    text.parse::<DocumentMut>()
        .map_err(|source| AgentErr::InstallParse {
            agent: AGENT,
            path: path.to_path_buf(),
            source: Box::new(source),
        })
}

fn inspect_status_line(path: &Path, doc: &DocumentMut) -> Result<Option<StatusLineTable>> {
    let Some(ui) = doc.get(UI_KEY) else {
        return Ok(None);
    };
    let Some(ui_table) = ui.as_table_like() else {
        return Err(AgentErr::Install {
            agent: AGENT,
            reason: format!(
                "expected `{UI_KEY}` in {} to be a TOML table; found {}",
                path.display(),
                item_type_name(ui),
            ),
        });
    };
    let Some(sl) = ui_table.get(STATUS_LINE_KEY) else {
        return Ok(None);
    };
    let Some(table) = StatusLineTable::from_item(sl) else {
        return Err(AgentErr::Install {
            agent: AGENT,
            reason: format!(
                "expected `{UI_KEY}.{STATUS_LINE_KEY}` in {} to be a TOML table; found {}",
                path.display(),
                item_type_name(sl),
            ),
        });
    };
    Ok(Some(table))
}

fn item_type_name(item: &Item) -> &'static str {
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

fn new_table_prefix(doc: &DocumentMut) -> &'static str {
    let rendered = doc.to_string();
    if rendered.is_empty() || rendered.ends_with("\n\n") {
        ""
    } else if rendered.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    }
}

fn render_record(table: &StatusLineTable) -> String {
    let mut record = DocumentMut::new();
    match table {
        StatusLineTable::Table(table) => {
            let mut saved = table.clone();
            saved.set_position(None);
            saved.decor_mut().set_prefix("");
            saved.decor_mut().set_suffix("");
            let mut ui = Table::new();
            if saved.is_dotted() {
                ui.set_dotted(true);
            } else {
                ui.set_implicit(true);
            }
            ui.insert(STATUS_LINE_KEY, Item::Table(saved));
            record.insert(UI_KEY, Item::Table(ui));
        }
        StatusLineTable::Inline(inline) => {
            let mut saved = inline.clone();
            saved.decor_mut().set_prefix(" ");
            saved.decor_mut().set_suffix("");
            let mut ui = Table::new();
            ui.insert(STATUS_LINE_KEY, Item::Value(Value::InlineTable(saved)));
            record.insert(UI_KEY, Item::Table(ui));
        }
    }
    record.to_string()
}

fn tables_semantically_equal(left: &StatusLineTable, right: &StatusLineTable) -> bool {
    let left_val = toml::from_str::<toml::Value>(&render_record(left)).ok();
    let right_val = toml::from_str::<toml::Value>(&render_record(right)).ok();
    left_val.is_some() && left_val == right_val
}

fn restore_status_line(doc: &mut DocumentMut, restored: StatusLineTable) {
    let Some(current) = doc
        .get_mut(UI_KEY)
        .and_then(Item::as_table_like_mut)
        .and_then(|ui| ui.get_mut(STATUS_LINE_KEY))
    else {
        return;
    };
    match current {
        Item::Table(cur) => {
            let mut table = restored.into_table();
            table.set_position(cur.position());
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

fn remove_status_line(doc: &mut DocumentMut) {
    let remove_ui = match doc.get_mut(UI_KEY) {
        Some(Item::Table(ui_table)) => {
            ui_table.remove(STATUS_LINE_KEY);
            ui_table.is_empty() && ui_table.is_implicit()
        }
        Some(Item::Value(Value::InlineTable(ui_inline))) => {
            ui_inline.remove(STATUS_LINE_KEY);
            false
        }
        _ => false,
    };
    if remove_ui {
        doc.remove(UI_KEY);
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
