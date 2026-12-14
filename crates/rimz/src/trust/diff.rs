use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::item::{HASH_PREFIX, tagged_toml_leaf};
use super::store::{GrantedContent, WorkflowFileSnapshot};

pub const BINARY_OR_LARGE_CHANGED: &str = "binary or large file changed";

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SurfaceDiffEntry {
    pub kind: SurfaceDiffKind,
    pub path: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granted: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<Value>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceDiffKind {
    Added,
    Removed,
    Changed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WorkflowFileDiff {
    pub path: String,
    pub change: SurfaceDiffKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemDiff {
    Config {
        entries: Vec<SurfaceDiffEntry>,
    },
    Text {
        granted: String,
        current: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Workflow {
        files: Vec<WorkflowFileDiff>,
    },
    Message {
        detail: String,
    },
}

pub(super) fn parse_unbounded_json(json: &str) -> std::result::Result<Value, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(json);
    de.disable_recursion_limit();
    let value = Value::deserialize(&mut de)?;
    de.end()?;
    Ok(value)
}

fn definition_bytes_hash(digest: &str) -> Option<&str> {
    let rest = digest
        .strip_prefix("symlink-file:")
        .or_else(|| digest.strip_prefix("symlink-file-raw:"))
        .unwrap_or(digest);
    let after_prefix = rest.strip_prefix(HASH_PREFIX)?;
    let hex = after_prefix.get(..64)?;
    hex.bytes()
        .all(|byte| byte.is_ascii_hexdigit())
        .then_some(hex)
}

fn symlink_target_part(digest: &str) -> Option<(bool, &str)> {
    let (raw, rest) = match digest.strip_prefix("symlink-file-raw:") {
        Some(rest) => (true, rest),
        None => (false, digest.strip_prefix("symlink-file:")?),
    };
    let after_hash = rest.strip_prefix(HASH_PREFIX)?.get(64..)?;
    after_hash.split_once(':').map(|(_, target)| (raw, target))
}

fn render_symlink_target(link: Option<&str>, digest: Option<&str>) -> String {
    match (link, digest.and_then(symlink_target_part)) {
        (None, _) => "(regular file)".to_owned(),
        (Some(text), Some((true, hex))) => format!("{text} (bytes {hex})"),
        (Some(text), _) => text.to_owned(),
    }
}

pub(super) fn diff_item_content(
    granted: &GrantedContent,
    current: &GrantedContent,
    granted_digest: Option<&str>,
    current_digest: Option<&str>,
) -> ItemDiff {
    match (granted, current) {
        (GrantedContent::Config { json: g_json }, GrantedContent::Config { json: c_json }) => {
            let g_val = match parse_unbounded_json(g_json) {
                Ok(val) => val,
                Err(source) => {
                    return ItemDiff::Message {
                        detail: format!("stored config JSON unreadable: {source}"),
                    };
                }
            };
            // Live config content is produced by `toml_to_canonical_json`, so it always parses.
            let c_val = parse_unbounded_json(c_json).expect("live canonical config JSON parses");
            ItemDiff::Config {
                entries: config_value_diff(&g_val, &c_val),
            }
        }
        (
            GrantedContent::File {
                mode: g_mode,
                symlink_target: g_link,
                text: g_text,
                ..
            },
            GrantedContent::File {
                mode: c_mode,
                symlink_target: c_link,
                text: c_text,
                ..
            },
        ) => {
            let mut notes = Vec::new();
            let encoded_target_changed = match (granted_digest, current_digest) {
                (Some(g_digest), Some(c_digest)) => {
                    symlink_target_part(g_digest) != symlink_target_part(c_digest)
                }
                _ => false,
            };
            if g_link != c_link || encoded_target_changed {
                notes.push(format!(
                    "symlink target changed: {} -> {}",
                    render_symlink_target(g_link.as_deref(), granted_digest),
                    render_symlink_target(c_link.as_deref(), current_digest),
                ));
            }
            if g_mode != c_mode {
                notes.push(format!("file mode changed: {g_mode} -> {c_mode}"));
            }
            let note = (!notes.is_empty()).then(|| notes.join("; "));
            match (g_text, c_text) {
                (Some(old), Some(new)) if old != new => ItemDiff::Text {
                    granted: old.clone(),
                    current: new.clone(),
                    note,
                },
                (Some(_), Some(_)) => ItemDiff::Message {
                    detail: note.unwrap_or_else(|| BINARY_OR_LARGE_CHANGED.to_owned()),
                },
                _ => {
                    let bytes_changed = g_text.is_some() != c_text.is_some()
                        || match (
                            granted_digest.and_then(definition_bytes_hash),
                            current_digest.and_then(definition_bytes_hash),
                        ) {
                            (Some(old_hash), Some(new_hash)) => old_hash != new_hash,
                            _ => true,
                        };
                    if bytes_changed {
                        notes.insert(0, BINARY_OR_LARGE_CHANGED.to_owned());
                    }
                    ItemDiff::Message {
                        detail: if notes.is_empty() {
                            BINARY_OR_LARGE_CHANGED.to_owned()
                        } else {
                            notes.join("; ")
                        },
                    }
                }
            }
        }
        (
            GrantedContent::Workflow { files: g_files },
            GrantedContent::Workflow { files: c_files },
        ) => {
            let keys: BTreeSet<&String> = g_files.keys().chain(c_files.keys()).collect();
            let mut files = Vec::new();
            for key in keys {
                match (g_files.get(key), c_files.get(key)) {
                    (None, Some(cur)) => files.push(WorkflowFileDiff {
                        path: key.clone(),
                        change: SurfaceDiffKind::Added,
                        granted: None,
                        current: cur.text.clone(),
                        note: workflow_single_side_note(cur),
                    }),
                    (Some(old), None) => files.push(WorkflowFileDiff {
                        path: key.clone(),
                        change: SurfaceDiffKind::Removed,
                        granted: old.text.clone(),
                        current: None,
                        note: workflow_single_side_note(old),
                    }),
                    (Some(old), Some(cur)) if old.digest == cur.digest && old.mode == cur.mode => {}
                    (Some(old), Some(cur)) => {
                        files.push(diff_workflow_file(key, old, cur));
                    }
                    (None, None) => {}
                }
            }
            ItemDiff::Workflow { files }
        }
        _ => ItemDiff::Message {
            detail: "item content format changed".to_owned(),
        },
    }
}

fn workflow_single_side_note(snap: &WorkflowFileSnapshot) -> Option<String> {
    if snap.text.is_none() {
        if is_file_mode(&snap.mode) {
            Some("binary or large file".to_owned())
        } else {
            Some(snap.digest.clone())
        }
    } else if snap.mode != "file" {
        Some(snap.mode.clone())
    } else {
        None
    }
}

fn diff_workflow_file(
    path: &str,
    old: &WorkflowFileSnapshot,
    cur: &WorkflowFileSnapshot,
) -> WorkflowFileDiff {
    match (&old.text, &cur.text) {
        (Some(g_text), Some(c_text)) if g_text != c_text => WorkflowFileDiff {
            path: path.to_owned(),
            change: SurfaceDiffKind::Changed,
            granted: Some(g_text.clone()),
            current: Some(c_text.clone()),
            note: (old.mode != cur.mode)
                .then(|| format!("mode changed: {} -> {}", old.mode, cur.mode)),
        },
        (Some(_), Some(_)) => WorkflowFileDiff {
            path: path.to_owned(),
            change: SurfaceDiffKind::Changed,
            granted: None,
            current: None,
            note: Some(if old.mode != cur.mode {
                format!("mode changed: {} -> {}", old.mode, cur.mode)
            } else {
                format!("{} -> {}", old.digest, cur.digest)
            }),
        },
        _ => {
            let note = if is_file_mode(&old.mode) && is_file_mode(&cur.mode) {
                BINARY_OR_LARGE_CHANGED.to_owned()
            } else {
                format!("{} -> {}", old.digest, cur.digest)
            };
            WorkflowFileDiff {
                path: path.to_owned(),
                change: SurfaceDiffKind::Changed,
                granted: None,
                current: None,
                note: Some(note),
            }
        }
    }
}

fn is_file_mode(mode: &str) -> bool {
    matches!(mode, "file" | "file+x" | "symlink-file" | "symlink-file+x")
}

pub(super) fn config_value_diff(granted: &Value, current: &Value) -> Vec<SurfaceDiffEntry> {
    let mut entries = Vec::new();
    diff_value(&mut Vec::new(), Some(granted), Some(current), &mut entries);
    entries
}

fn render_tagged_toml(kind: &str, raw: &str) -> String {
    if kind == "float" && raw == "NaN" {
        "nan".to_owned()
    } else {
        raw.to_owned()
    }
}

fn render_diff_value(value: &Value) -> Value {
    if let Some((kind, raw)) = tagged_toml_leaf(value) {
        return Value::String(render_tagged_toml(kind, raw));
    }
    match value {
        Value::Array(items) => Value::Array(items.iter().map(render_diff_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, child)| (key.clone(), render_diff_value(child)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn render_diff_side(value: &Value, other_is_tagged: bool) -> Value {
    if other_is_tagged && let Value::String(text) = value {
        // Any Rust &str serializes to a quoted JSON string.
        return Value::String(serde_json::to_string(text).expect("diff string serializes"));
    }
    render_diff_value(value)
}

fn diff_value(
    path: &mut Vec<String>,
    granted: Option<&Value>,
    current: Option<&Value>,
    entries: &mut Vec<SurfaceDiffEntry>,
) {
    match (granted, current) {
        (Some(left @ Value::Object(left_map)), Some(right @ Value::Object(right_map)))
            if tagged_toml_leaf(left).is_none() && tagged_toml_leaf(right).is_none() =>
        {
            let keys: BTreeSet<_> = left_map.keys().chain(right_map.keys()).collect();
            for key in keys {
                path.push(key.to_owned());
                diff_value(path, left_map.get(key), right_map.get(key), entries);
                path.pop();
            }
        }
        (Some(Value::Array(left)), Some(Value::Array(right))) => {
            for index in 0..left.len().max(right.len()) {
                path.push(format!("[{index}]"));
                diff_value(path, left.get(index), right.get(index), entries);
                path.pop();
            }
        }
        (Some(left), Some(right)) if left == right => {}
        (Some(left), Some(right)) => {
            let left_tagged = tagged_toml_leaf(left).is_some();
            let right_tagged = tagged_toml_leaf(right).is_some();
            entries.push(SurfaceDiffEntry {
                kind: SurfaceDiffKind::Changed,
                path: path.clone(),
                granted: Some(render_diff_side(left, right_tagged)),
                current: Some(render_diff_side(right, left_tagged)),
            });
        }
        (None, Some(right)) => push_missing(path, right, SurfaceDiffKind::Added, entries),
        (Some(left), None) => push_missing(path, left, SurfaceDiffKind::Removed, entries),
        (None, None) => {}
    }
}

fn push_missing(
    path: &mut Vec<String>,
    value: &Value,
    kind: SurfaceDiffKind,
    entries: &mut Vec<SurfaceDiffEntry>,
) {
    match value {
        Value::Object(map) if !map.is_empty() && tagged_toml_leaf(value).is_none() => {
            for (key, child) in map {
                path.push(key.clone());
                push_missing(path, child, kind, entries);
                path.pop();
            }
        }
        Value::Array(values) if !values.is_empty() => {
            for (index, child) in values.iter().enumerate() {
                path.push(format!("[{index}]"));
                push_missing(path, child, kind, entries);
                path.pop();
            }
        }
        _ => {
            let rendered = render_diff_value(value);
            let (granted, current) = if kind == SurfaceDiffKind::Added {
                (None, Some(rendered))
            } else {
                (Some(rendered), None)
            };
            entries.push(SurfaceDiffEntry {
                kind,
                path: path.clone(),
                granted,
                current,
            });
        }
    }
}
