//! Marker-free, comment-preserving TOML `[mcp_servers.rimz]` ownership for
//! Grok Build.
//!
//! Grok's unified daemon scrubs a stdio MCP child's environment down to `HOME`
//! and `PATH`, so the installed `[mcp_servers.rimz]` entry expands
//! `RIMZ_MCP_SERVE` and `RIMZ_MCP_CWD` explicitly with `${VAR:-}` and passes
//! `--parent-env` so the server restores the room's environment from its
//! per-window daemon parent. Outside RimZ, both expand empty and
//! `rimz mcp serve --launch-env --parent-env` exits 0 at once.
//! Any pre-existing user `[mcp_servers.rimz]` table is saved in a mode-`0600`
//! TOML record holding only `[mcp_servers.rimz]` and restored on uninstall.

use std::path::Path;

use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, Value};

use crate::agents::{Result, ShippedMcpState, read_optional_file, settings_json};
use crate::mcp::catalog::SERVER_NAME;
use crate::mcp::launch_env::{ENV_CWD, ENV_SERVE};

use super::statusline::{
    StateChange, TomlTableEntry, inspect_nested_table, new_table_prefix, parse_doc,
    read_nested_record, remove_nested_table, render_nested_record, restore_nested_table,
    tables_semantically_equal_at,
};

const AGENT: &str = "grok";
const MCP_SERVERS_KEY: &str = "mcp_servers";
const MCP_COMMAND: &str = "rimz";
const MCP_ARGS: [&str; 4] = ["mcp", "serve", "--launch-env", "--parent-env"];
const ENV_SERVE_EXPANSION: &str = "${RIMZ_MCP_SERVE:-}";
const ENV_CWD_EXPANSION: &str = "${RIMZ_MCP_CWD:-}";

pub(super) struct OwnedTomlMcpServer;

/// Planned `[mcp_servers.rimz]` edit within a shared `config.toml` document.
pub(super) struct McpDocPlan {
    pub(super) changed: bool,
    pub(super) state: StateChange,
}

/// Validated strip decision for `[mcp_servers.rimz]`, loaded before any file write.
pub(super) enum McpStrip {
    None,
    Restore(TomlTableEntry),
    Remove,
}

enum McpTableMode {
    Owned { exact_installed: bool },
    User,
}

impl OwnedTomlMcpServer {
    /// Plan `[mcp_servers.rimz]` edits in `doc` and record changes without touching disk.
    pub(super) fn plan_in_doc(
        &self,
        config_path: &Path,
        state_path: &Path,
        doc: &mut DocumentMut,
    ) -> Result<McpDocPlan> {
        let existing =
            inspect_nested_table(config_path, doc, MCP_SERVERS_KEY, SERVER_NAME)?.map(|table| {
                let mode = classify_table(&table);
                (table, mode)
            });

        let keeps_record = existing
            .as_ref()
            .is_some_and(|(_, mode)| matches!(mode, McpTableMode::Owned { .. }));
        let (displaced_record, changed) = match existing {
            None => {
                insert_fresh(doc);
                (None, true)
            }
            Some((table, McpTableMode::User)) => {
                let record = render_nested_record(MCP_SERVERS_KEY, SERVER_NAME, &table);
                replace_existing(doc);
                (Some(record), true)
            }
            Some((_, McpTableMode::Owned { exact_installed })) => {
                if exact_installed {
                    (None, false)
                } else {
                    replace_existing(doc);
                    (None, true)
                }
            }
        };

        let state = if let Some(record) = displaced_record {
            StateChange::Write(record)
        } else if !keeps_record && settings_json::read_optional_bytes(AGENT, state_path)?.is_some()
        {
            StateChange::Remove
        } else {
            StateChange::Keep
        };

        Ok(McpDocPlan { changed, state })
    }

    pub(super) fn installed_at(&self, config_path: &Path) -> bool {
        matches!(
            read_classified(config_path),
            Some(McpTableMode::Owned {
                exact_installed: true
            })
        )
    }

    pub(super) fn artifact_at(&self, config_path: &Path) -> bool {
        matches!(
            read_classified(config_path),
            Some(McpTableMode::Owned { .. })
        )
    }

    pub(super) fn outdated_at(&self, config_path: &Path) -> bool {
        matches!(
            read_classified(config_path),
            Some(McpTableMode::Owned {
                exact_installed: false
            })
        )
    }

    pub(super) fn shipped_state_at(&self, config_path: &Path) -> ShippedMcpState {
        let text = match read_optional_file(AGENT, config_path) {
            Ok(Some(text)) => text,
            Ok(None) => return ShippedMcpState::Missing,
            Err(_) => return ShippedMcpState::Drifted,
        };
        let Ok(doc) = parse_doc(config_path, &text) else {
            return ShippedMcpState::Drifted;
        };
        let table = match inspect_nested_table(config_path, &doc, MCP_SERVERS_KEY, SERVER_NAME) {
            Ok(Some(table)) => table,
            Ok(None) => return ShippedMcpState::Missing,
            Err(_) => return ShippedMcpState::Drifted,
        };
        match classify_table(&table) {
            McpTableMode::Owned {
                exact_installed: true,
            } => ShippedMcpState::Current,
            McpTableMode::Owned {
                exact_installed: false,
            }
            | McpTableMode::User => ShippedMcpState::Drifted,
        }
    }

    /// Inspect `doc` and validate `state_path` before mutating any file on uninstall.
    pub(super) fn prepare_strip(
        &self,
        config_path: &Path,
        state_path: &Path,
        doc: &DocumentMut,
    ) -> Result<McpStrip> {
        let Some(existing) = inspect_nested_table(config_path, doc, MCP_SERVERS_KEY, SERVER_NAME)?
        else {
            return Ok(McpStrip::None);
        };
        match classify_table(&existing) {
            McpTableMode::Owned { .. } => {
                match read_nested_record(state_path, MCP_SERVERS_KEY, SERVER_NAME)? {
                    Some(restored) => Ok(McpStrip::Restore(restored)),
                    None => Ok(McpStrip::Remove),
                }
            }
            McpTableMode::User => Ok(McpStrip::None),
        }
    }

    pub(super) fn apply_strip(&self, doc: &mut DocumentMut, strip: McpStrip) -> bool {
        match strip {
            McpStrip::None => false,
            McpStrip::Restore(restored) => {
                restore_nested_table(doc, MCP_SERVERS_KEY, SERVER_NAME, restored);
                true
            }
            McpStrip::Remove => {
                remove_nested_table(doc, MCP_SERVERS_KEY, SERVER_NAME);
                true
            }
        }
    }
}

fn read_classified(config_path: &Path) -> Option<McpTableMode> {
    let text = read_optional_file(AGENT, config_path).ok()??;
    let doc = parse_doc(config_path, &text).ok()?;
    let table = inspect_nested_table(config_path, &doc, MCP_SERVERS_KEY, SERVER_NAME).ok()??;
    Some(classify_table(&table))
}

fn classify_table(entry: &TomlTableEntry) -> McpTableMode {
    let table = entry.as_table_like();
    if !is_owned_table(table) {
        return McpTableMode::User;
    }
    let exact_installed = tables_semantically_equal_at(
        MCP_SERVERS_KEY,
        SERVER_NAME,
        entry,
        &TomlTableEntry::Table(canonical_table()),
    );
    McpTableMode::Owned { exact_installed }
}

/// Only RimZ writes `--launch-env` into a Grok server entry, so a hand-written
/// `rimz mcp serve` table stays the user's and is displaced to the record.
fn is_owned_table(table: &dyn TableLike) -> bool {
    if table.get("command").and_then(Item::as_str) != Some(MCP_COMMAND) {
        return false;
    }
    let Some(args) = table.get("args").and_then(Item::as_array) else {
        return false;
    };
    let strings: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
    strings.len() == args.len()
        && strings.starts_with(&["mcp", "serve"])
        && strings.contains(&"--launch-env")
}

fn canonical_args() -> Array {
    let mut array = Array::new();
    for arg in MCP_ARGS {
        array.push(arg);
    }
    array
}

fn canonical_env() -> InlineTable {
    let mut env = InlineTable::new();
    env.insert(ENV_SERVE, Value::from(ENV_SERVE_EXPANSION));
    env.insert(ENV_CWD, Value::from(ENV_CWD_EXPANSION));
    env.fmt();
    env
}

fn canonical_table() -> Table {
    let mut table = Table::new();
    table.insert("command", toml_edit::value(MCP_COMMAND));
    table.insert("args", Item::Value(Value::Array(canonical_args())));
    table.insert("env", Item::Value(Value::InlineTable(canonical_env())));
    table
}

fn canonical_inline_table() -> InlineTable {
    let mut inline = InlineTable::new();
    inline.insert("command", Value::from(MCP_COMMAND));
    inline.insert("args", Value::Array(canonical_args()));
    inline.insert("env", Value::InlineTable(canonical_env()));
    inline.fmt();
    inline
}

fn insert_fresh(doc: &mut DocumentMut) {
    let prefix = new_table_prefix(doc);
    if let Some(Item::Value(Value::InlineTable(servers_inline))) = doc.get_mut(MCP_SERVERS_KEY) {
        servers_inline.insert(SERVER_NAME, Value::InlineTable(canonical_inline_table()));
        if let Some(mut key) = servers_inline.key_mut(SERVER_NAME) {
            key.leaf_decor_mut().set_prefix(" ");
        }
        if let Some(val) = servers_inline.get_mut(SERVER_NAME) {
            val.decor_mut().set_prefix(" ");
            val.decor_mut().set_suffix(" ");
        }
        return;
    }

    let mut entry = canonical_table();
    entry.set_position(Some(isize::MAX));
    entry.decor_mut().set_prefix(prefix);

    if let Some(Item::Table(servers)) = doc.get_mut(MCP_SERVERS_KEY) {
        servers.insert(SERVER_NAME, Item::Table(entry));
    } else {
        let mut servers = Table::new();
        servers.set_implicit(true);
        servers.insert(SERVER_NAME, Item::Table(entry));
        doc.insert(MCP_SERVERS_KEY, Item::Table(servers));
    }
}

fn replace_existing(doc: &mut DocumentMut) {
    let Some(servers) = doc
        .get_mut(MCP_SERVERS_KEY)
        .and_then(Item::as_table_like_mut)
    else {
        return;
    };
    let Some(existing) = servers.get_mut(SERVER_NAME) else {
        return;
    };
    match existing {
        Item::Table(table) => {
            table.clear();
            table.insert("command", toml_edit::value(MCP_COMMAND));
            table.insert("args", Item::Value(Value::Array(canonical_args())));
            table.insert("env", Item::Value(Value::InlineTable(canonical_env())));
        }
        Item::Value(Value::InlineTable(inline)) => {
            let outer_decor = inline.decor().clone();
            let mut replacement = canonical_inline_table();
            *replacement.decor_mut() = outer_decor;
            *inline = replacement;
        }
        _ => {}
    }
}
