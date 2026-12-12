use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::store::{GrantedContent, WorkflowFileSnapshot};
use super::{Result, TrustErr};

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
    Config { entries: Vec<SurfaceDiffEntry> },
    Text { granted: String, current: String },
    Workflow { files: Vec<WorkflowFileDiff> },
    Message { detail: String },
}

pub(super) fn parse_unbounded_json(json: &str) -> std::result::Result<Value, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(json);
    de.disable_recursion_limit();
    let value = Value::deserialize(&mut de)?;
    de.end()?;
    Ok(value)
}

pub(super) fn diff_item_content(
    record_path: &Path,
    granted: &GrantedContent,
    current: &GrantedContent,
) -> Result<ItemDiff> {
    match (granted, current) {
        (GrantedContent::Config { json: g_json }, GrantedContent::Config { json: c_json }) => {
            let g_val = parse_unbounded_json(g_json).map_err(|source| {
                TrustErr::RecordSurfaceJson {
                    path: record_path.to_path_buf(),
                    source,
                }
            })?;
            // Live config content is produced by `toml_to_canonical_json`, so it always parses.
            let c_val = parse_unbounded_json(c_json).expect("live canonical config JSON parses");
            Ok(ItemDiff::Config {
                entries: executable_surface_diff(&g_val, &c_val),
            })
        }
        (
            GrantedContent::File {
                mode: g_mode,
                symlink_target: g_link,
                text: g_text,
            },
            GrantedContent::File {
                mode: c_mode,
                symlink_target: c_link,
                text: c_text,
            },
        ) => {
            if let (Some(old), Some(new)) = (g_text, c_text)
                && old != new
            {
                return Ok(ItemDiff::Text {
                    granted: old.clone(),
                    current: new.clone(),
                });
            }
            if g_link != c_link {
                return Ok(ItemDiff::Message {
                    detail: format!(
                        "symlink target changed: {} -> {}",
                        g_link.as_deref().unwrap_or("(regular file)"),
                        c_link.as_deref().unwrap_or("(regular file)"),
                    ),
                });
            }
            if g_mode != c_mode {
                return Ok(ItemDiff::Message {
                    detail: format!("file mode changed: {g_mode} -> {c_mode}"),
                });
            }
            Ok(ItemDiff::Message {
                detail: BINARY_OR_LARGE_CHANGED.to_owned(),
            })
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
            Ok(ItemDiff::Workflow { files })
        }
        _ => Ok(ItemDiff::Message {
            detail: "item content format changed".to_owned(),
        }),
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

pub(super) fn executable_surface_diff(granted: &Value, current: &Value) -> Vec<SurfaceDiffEntry> {
    let mut entries = Vec::new();
    diff_value(&mut Vec::new(), Some(granted), Some(current), &mut entries);
    entries
}

fn diff_value(
    path: &mut Vec<String>,
    granted: Option<&Value>,
    current: Option<&Value>,
    entries: &mut Vec<SurfaceDiffEntry>,
) {
    match (granted, current) {
        (Some(Value::Object(left)), Some(Value::Object(right))) => {
            let keys: BTreeSet<_> = left.keys().chain(right.keys()).collect();
            for key in keys {
                path.push(key.to_owned());
                diff_value(path, left.get(key), right.get(key), entries);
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
        (Some(left), Some(right)) => entries.push(SurfaceDiffEntry {
            kind: SurfaceDiffKind::Changed,
            path: path.clone(),
            granted: Some(left.clone()),
            current: Some(right.clone()),
        }),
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
        Value::Object(map) if !map.is_empty() => {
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
        _ => entries.push(SurfaceDiffEntry {
            kind,
            path: path.clone(),
            granted: (kind != SurfaceDiffKind::Added).then(|| value.clone()),
            current: (kind == SurfaceDiffKind::Added).then(|| value.clone()),
        }),
    }
}
