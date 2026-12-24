use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::agents::launch_settings::union_settings_array;
use crate::agents::{FolderTrust, FolderTrustGap, FolderTrustPreview};
use crate::worktree::LinkedWorktree;

const TRUSTED: &str = "trustedWorkspaces";

struct Saved {
    original: Option<String>,
    entries: Vec<String>,
    allow: Vec<String>,
}

#[derive(PartialEq)]
enum Cover {
    Exact,
    Inherited,
    Untrusted,
}

pub(super) fn folder_trust(
    cwd: &Path,
    repo_root: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> FolderTrust {
    let linked = crate::worktree::linked_worktree(cwd);
    let key = canonical(match &linked {
        Some(linked) => &linked.primary,
        None => repo_root.unwrap_or(cwd),
    });
    let (path, saved) = match read(login_env) {
        Ok(read) => read,
        Err((path, reason)) => {
            return FolderTrust::Undecided(FolderTrustGap {
                path,
                key,
                grant: Err(reason),
            });
        }
    };
    if cover(cwd, linked.as_ref(), &saved.entries) != Cover::Untrusted {
        return FolderTrust::Decided;
    }
    let grant =
        preview(saved.original, &key).map_err(|err| format!("repair `{}`: {err}", path.display()));
    FolderTrust::Undecided(FolderTrustGap { path, key, grant })
}

pub(super) fn apply_bridge(
    login_env: &BTreeMap<String, String>,
    cwd: &Path,
    object: &mut Map<String, Value>,
) -> Result<(), String> {
    let Ok((_, saved)) = read(login_env) else {
        return Ok(());
    };
    let linked = crate::worktree::linked_worktree(cwd);
    let bridge_trust = cover(cwd, linked.as_ref(), &saved.entries) == Cover::Inherited;
    if !bridge_trust && saved.allow.is_empty() {
        return Ok(());
    }
    if bridge_trust {
        let launch_dirs = [cwd.to_path_buf(), canonical(cwd)].map(|dir| dir.display().to_string());
        let list = object
            .entry(TRUSTED)
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| format!("{TRUSTED} must be an array"))?;
        for entry in saved.entries.into_iter().chain(launch_dirs) {
            let entry = Value::String(entry);
            if !list.contains(&entry) {
                list.push(entry);
            }
        }
    }
    if !saved.allow.is_empty() {
        union_settings_array(object, "permissions", "allow", saved.allow)?;
    }
    Ok(())
}

fn read(login_env: &BTreeMap<String, String>) -> Result<(PathBuf, Saved), (PathBuf, String)> {
    let path = super::install::settings_path(login_env)
        .map_err(|err| (PathBuf::new(), err.to_string()))?;
    let saved = crate::agents::folder_trust::read_trust_file(&path).and_then(|original| {
        let text = settings_text(original.as_deref());
        let value = match crate::agents::jsonc::from_slice(text.as_bytes()) {
            Ok(value) => value,
            Err(_) if crate::agents::jsonc::comment_refusal::<Value>(text.as_bytes()).is_some() => {
                Value::Object(Map::new())
            }
            Err(err) => return Err(format!("invalid JSON: {err}")),
        };
        let Value::Object(root) = value else {
            return Err("expected a JSON object".to_owned());
        };
        let entries = match root.get(TRUSTED) {
            None => Vec::new(),
            Some(Value::Array(entries)) => entries
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            Some(_) => return Err(format!("expected {TRUSTED} to be an array")),
        };
        let allow = match root.get("permissions") {
            None => Vec::new(),
            Some(Value::Object(permissions)) => match permissions.get("allow") {
                None => Vec::new(),
                Some(Value::Array(entries)) => entries
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                Some(_) => return Err("expected permissions.allow to be an array".to_owned()),
            },
            Some(_) => return Err("expected permissions to be an object".to_owned()),
        };
        Ok(Saved {
            original,
            entries,
            allow,
        })
    });
    match saved {
        Ok(saved) => Ok((path, saved)),
        Err(err) => {
            let reason = format!("repair `{}`: {err}", path.display());
            Err((path, reason))
        }
    }
}

fn cover(cwd: &Path, linked: Option<&LinkedWorktree>, entries: &[String]) -> Cover {
    let resolved = canonical(cwd);
    let named = |dir: &Path| entries.iter().any(|entry| Path::new(entry) == dir);
    if named(cwd) && named(&resolved) {
        return Cover::Exact;
    }
    let trusted: Vec<PathBuf> = entries
        .iter()
        .map(Path::new)
        .filter(|entry| entry.is_absolute())
        .map(canonical)
        .collect();
    let below_trusted = |dir: &Path| trusted.iter().any(|entry| dir.starts_with(entry));
    if below_trusted(&resolved)
        || linked.is_some_and(|linked| below_trusted(&canonical(&linked.primary)))
    {
        Cover::Inherited
    } else {
        Cover::Untrusted
    }
}

fn settings_text(original: Option<&str>) -> &str {
    let raw = original.unwrap_or("");
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    if stripped.trim().is_empty() {
        "{}"
    } else {
        stripped
    }
}

fn preview(original: Option<String>, key: &Path) -> Result<FolderTrustPreview, String> {
    let text = settings_text(original.as_deref());
    let mut root: Map<String, Value> = match serde_json::from_str(text) {
        Ok(root) => root,
        Err(err) => {
            if let Some(refusal) =
                crate::agents::jsonc::comment_refusal::<Map<String, Value>>(text.as_bytes())
            {
                return Err(refusal.reason().to_owned());
            }
            return Err(format!("invalid JSON: {err}"));
        }
    };
    root.entry(TRUSTED)
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| format!("expected {TRUSTED} to be an array"))?
        .push(Value::String(key.display().to_string()));
    let candidate = crate::agents::settings_json::render_json("antigravity", &root)
        .map_err(|err| err.to_string())?;
    Ok(FolderTrustPreview::new(original, candidate))
}

pub(super) fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.into())
}
