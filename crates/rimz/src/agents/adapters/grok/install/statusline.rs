//! Marker-free, comment-preserving TOML `[ui.status_line]` ownership for Grok Build.
//!
//! Mirrors `crates/rimz/src/agents/adapters/owned_statusline.rs` on a `toml_edit::DocumentMut`
//! without writing any RimZ marker key into Grok's `config.toml`:
//! - Installed means `type = "command"` with Grok's exact RimZ command, or a non-disabled user mode
//!   such as `builtin` left untouched (`CommandMode` semantics).
//! - Owned means `type` is `"command"`, absent, or disabled and `command` contains RimZ's marker. A
//!   leftover RimZ `command` under a non-command, non-disabled `type` stays untouched on install
//!   and preview, but counts as an artifact and is replaced or removed on uninstall.
//! - Any displaced `[ui.status_line]` table lives in a mode-`0600` TOML record holding only
//!   `[ui.status_line]`, so uninstall restores a newline-terminated, LF config exactly (a missing
//!   trailing newline is added and line endings come back LF).

use std::path::Path;

use toml_edit::{DocumentMut, Item, TableLike, Value};

use crate::agents::{AgentErr, Result, StatusLineChange};

use super::toml_table::{NestedTable, StateChange, TableStrip, TomlTableEntry, item_type_name};

const AGENT: &str = "grok";
const TABLE: NestedTable = NestedTable::new("ui", "status_line");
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
    Table(TableStrip),
    CleanLeftoverCommand(Option<String>),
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

impl OwnedTomlStatusLine {
    /// Plan `[ui.status_line]` edits in `doc` and record changes without touching disk.
    pub(super) fn plan_in_doc(
        &self,
        config_path: &Path,
        state_path: &Path,
        doc: &mut DocumentMut,
    ) -> Result<StatusLineDocPlan> {
        let existing = match TABLE.inspect(config_path, doc)? {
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
                TABLE.insert_fresh(doc, |table| self.populate(table, &[]));
                (Some(StatusLineChange::Added), None, true)
            }
            Some((table, TableMode::Disabled)) => {
                let record = TABLE.render_record(&table);
                TABLE.replace(doc, |table| self.populate(table, &[]));
                (Some(StatusLineChange::Added), Some(record), true)
            }
            Some((table, TableMode::UserCommand { command })) => {
                let record = TABLE.render_record(&table);
                let change = match command.filter(|cmd| !cmd.is_empty()) {
                    Some(original) => StatusLineChange::Wrapping { original },
                    None => StatusLineChange::Added,
                };
                let retained = retained_options(&table);
                TABLE.replace(doc, |table| self.populate(table, &retained));
                (Some(change), Some(record), true)
            }
            Some((table, TableMode::Owned { .. })) => {
                let changed = self.apply_owned_update(doc, &table);
                (Some(StatusLineChange::Unchanged), None, changed)
            }
            Some((_, TableMode::OtherMode { .. })) => (None, None, false),
        };

        let state = StateChange::plan(state_path, displaced_record, keeps_record)?;

        Ok(StatusLineDocPlan {
            changed,
            state,
            change,
        })
    }

    pub(super) fn installed_or_satisfied_at(&self, config_path: &Path) -> bool {
        self.read_classified(config_path).is_some_and(|(_, mode)| {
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
            .is_some_and(|(_, mode)| mode.has_artifact())
    }

    pub(super) fn outdated_at(&self, config_path: &Path) -> bool {
        self.read_classified(config_path)
            .is_some_and(|(existing, mode)| mode.is_owned() && self.owned_differs(&existing))
    }

    /// Return the wrapped user command from `state_path` only when the displaced
    /// table has `type = "command"`, a non-empty `command`, and no RimZ marker.
    pub(super) fn wrapped_command_at(&self, state_path: &Path) -> Option<String> {
        let saved = TABLE.read_record(state_path).ok()??;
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
        let Some(existing) = TABLE.inspect(config_path, doc)? else {
            return Ok(StatusLineStrip::Table(TableStrip::Keep));
        };
        match self.classify_table(config_path, existing.as_table_like())? {
            TableMode::Owned { .. } => TABLE.plan_strip(state_path).map(StatusLineStrip::Table),
            TableMode::OtherMode {
                leftover_marker_command: true,
            } => {
                let replacement = TABLE
                    .read_record(state_path)?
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
            } => Ok(StatusLineStrip::Table(TableStrip::Keep)),
        }
    }

    pub(super) fn apply_strip(&self, doc: &mut DocumentMut, strip: StatusLineStrip) -> bool {
        match strip {
            StatusLineStrip::Table(strip) => TABLE.apply_strip(doc, strip),
            StatusLineStrip::CleanLeftoverCommand(replacement) => {
                clean_leftover_command(doc, replacement.as_deref());
                true
            }
        }
    }

    fn read_classified(&self, config_path: &Path) -> Option<(TomlTableEntry, TableMode)> {
        TABLE.read_classified(config_path, |table| {
            self.classify_table(config_path, table.as_table_like())
        })
    }

    fn owned_differs(&self, existing: &TomlTableEntry) -> bool {
        let retained = retained_options(existing);
        !TABLE.matches_canonical(existing, |table| self.populate(table, &retained))
    }

    fn apply_owned_update(&self, doc: &mut DocumentMut, existing: &TomlTableEntry) -> bool {
        if !self.owned_differs(existing) {
            return false;
        }
        let retained = retained_options(existing);
        TABLE.replace(doc, |table| self.populate(table, &retained))
    }

    fn populate(&self, table: &mut dyn TableLike, retained: &[(&'static str, Value)]) {
        table.insert("type", toml_edit::value("command"));
        table.insert("command", toml_edit::value(self.command));
        for (key, val) in retained {
            table.insert(key, Item::Value(val.clone()));
        }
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
}

fn retained_options(existing: &TomlTableEntry) -> Vec<(&'static str, Value)> {
    let table = existing.as_table_like();
    RETAINED_KEYS
        .iter()
        .filter_map(|key| {
            let mut val = table.get(key)?.as_value()?.clone();
            val.decor_mut().clear();
            Some((*key, val))
        })
        .collect()
}

fn clean_leftover_command(doc: &mut DocumentMut, replacement: Option<&str>) {
    let Some(table) = TABLE.table_like_mut(doc) else {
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
