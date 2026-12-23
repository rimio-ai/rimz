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

use toml_edit::{Array, DocumentMut, InlineTable, Item, TableLike, Value};

use crate::agents::{Result, ShippedMcpState};
use crate::mcp::catalog::SERVER_NAME;
use crate::mcp::launch_env::{ENV_CWD, ENV_SERVE};

use super::toml_table::{NestedTable, StateChange, TableStrip, TomlTableEntry};

pub(super) const TABLE: NestedTable = NestedTable::new("mcp_servers", SERVER_NAME);
const MCP_COMMAND: &str = "rimz";
const MCP_ARGS: [&str; 4] = ["mcp", "serve", "--launch-env", "--parent-env"];
const ENV_SERVE_EXPANSION: &str = "${RIMZ_MCP_SERVE:-}";
const ENV_CWD_EXPANSION: &str = "${RIMZ_MCP_CWD:-}";

/// Planned `[mcp_servers.rimz]` edit within a shared `config.toml` document.
pub(super) struct McpDocPlan {
    pub(super) changed: bool,
    pub(super) state: StateChange,
}

enum McpTableMode {
    Owned { exact_installed: bool },
    User,
}

/// Plan `[mcp_servers.rimz]` edits in `doc` and record changes without touching disk.
pub(super) fn plan_in_doc(
    config_path: &Path,
    state_path: &Path,
    doc: &mut DocumentMut,
) -> Result<McpDocPlan> {
    let existing = TABLE.inspect(config_path, doc)?.map(|table| {
        let mode = classify_table(&table);
        (table, mode)
    });

    let keeps_record = existing
        .as_ref()
        .is_some_and(|(_, mode)| matches!(mode, McpTableMode::Owned { .. }));
    let (displaced_record, changed) = match existing {
        None => {
            TABLE.insert_fresh(doc, populate_canonical);
            (None, true)
        }
        Some((table, McpTableMode::User)) => {
            let record = TABLE.render_record(&table);
            TABLE.replace(doc, populate_canonical);
            (Some(record), true)
        }
        Some((_, McpTableMode::Owned { exact_installed })) => {
            if exact_installed {
                (None, false)
            } else {
                TABLE.replace(doc, populate_canonical);
                (None, true)
            }
        }
    };

    let state = StateChange::plan(state_path, displaced_record, keeps_record)?;

    Ok(McpDocPlan { changed, state })
}

pub(super) fn installed_at(config_path: &Path) -> bool {
    matches!(
        read_classified(config_path),
        Some(McpTableMode::Owned {
            exact_installed: true
        })
    )
}

pub(super) fn artifact_at(config_path: &Path) -> bool {
    matches!(
        read_classified(config_path),
        Some(McpTableMode::Owned { .. })
    )
}

pub(super) fn outdated_at(config_path: &Path) -> bool {
    matches!(
        read_classified(config_path),
        Some(McpTableMode::Owned {
            exact_installed: false
        })
    )
}

pub(super) fn shipped_state_at(config_path: &Path) -> ShippedMcpState {
    match TABLE.read(config_path) {
        Ok(None) => ShippedMcpState::Missing,
        Err(_) => ShippedMcpState::Drifted,
        Ok(Some(table)) => match classify_table(&table) {
            McpTableMode::Owned {
                exact_installed: true,
            } => ShippedMcpState::Current,
            McpTableMode::Owned {
                exact_installed: false,
            }
            | McpTableMode::User => ShippedMcpState::Drifted,
        },
    }
}

/// Inspect `doc` and validate `state_path` before mutating any file on uninstall.
pub(super) fn prepare_strip(
    config_path: &Path,
    state_path: &Path,
    doc: &DocumentMut,
) -> Result<TableStrip> {
    let Some(existing) = TABLE.inspect(config_path, doc)? else {
        return Ok(TableStrip::Keep);
    };
    match classify_table(&existing) {
        McpTableMode::Owned { .. } => TABLE.plan_strip(state_path),
        McpTableMode::User => Ok(TableStrip::Keep),
    }
}

fn read_classified(config_path: &Path) -> Option<McpTableMode> {
    TABLE
        .read_classified(config_path, |table| Ok(classify_table(table)))
        .map(|(_, mode)| mode)
}

fn classify_table(entry: &TomlTableEntry) -> McpTableMode {
    if !is_owned_table(entry.as_table_like()) {
        return McpTableMode::User;
    }
    McpTableMode::Owned {
        exact_installed: TABLE.matches_canonical(entry, populate_canonical),
    }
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

fn populate_canonical(table: &mut dyn TableLike) {
    table.insert("command", toml_edit::value(MCP_COMMAND));
    table.insert("args", Item::Value(Value::Array(canonical_args())));
    table.insert("env", Item::Value(Value::InlineTable(canonical_env())));
}
