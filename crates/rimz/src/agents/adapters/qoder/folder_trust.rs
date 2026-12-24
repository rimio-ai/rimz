use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::agents::{FolderTrust, FolderTrustGap, FolderTrustPreview};

pub(super) fn is_trusted(cwd: &Path, user_settings: Option<&Value>) -> bool {
    let key = canonical_key(cwd);
    user_settings.is_some_and(|settings| trusts(settings, &key))
}

fn canonical_key(cwd: &Path) -> PathBuf {
    crate::disk::paths::canonicalize_existing_prefix(cwd)
        .ok()
        .flatten()
        .unwrap_or_else(|| cwd.into())
}

pub(super) fn folder_trust(cwd: &Path, env: &BTreeMap<String, String>) -> FolderTrust {
    let key = canonical_key(cwd);
    let path = match super::install::settings_path(env) {
        Ok(path) => path,
        Err(err) => {
            return FolderTrust::Undecided(FolderTrustGap {
                path: Default::default(),
                key,
                grant: Err(err.to_string()),
            });
        }
    };
    let parsed = crate::agents::folder_trust::read_trust_file(&path).and_then(|original| {
        let value: Value =
            crate::agents::jsonc::from_slice(settings_body(original.as_deref()).as_bytes())
                .map_err(|err| err.to_string())?;
        if !value.is_object() {
            return Err("expected a JSON object".into());
        }
        Ok((original, value))
    });
    let grant = match parsed {
        Ok((_, value)) if trusts(&value, &key) => return FolderTrust::Decided,
        Ok((original, _)) => preview(original, &key),
        Err(err) => Err(err),
    }
    .map_err(|err| format!("repair `{}`: {err}", path.display()));
    FolderTrust::Undecided(FolderTrustGap { path, key, grant })
}

fn trusts(settings: &Value, key: &Path) -> bool {
    if settings.pointer("/security/folderTrust/enabled") == Some(&Value::Bool(false)) {
        return true;
    }
    ["trustDirectories", "additionalDirectories"]
        .iter()
        .filter_map(|name| settings.get("permissions")?.get(*name)?.as_array())
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|entry| {
            let entry = Path::new(entry);
            if entry.is_absolute() {
                crate::disk::paths::canonicalize_existing_prefix(entry)
                    .ok()
                    .flatten()
                    .or_else(|| Some(entry.into()))
            } else {
                entry.canonicalize().ok()
            }
        })
        .any(|entry| key.starts_with(entry))
}

fn settings_body(original: Option<&str>) -> &str {
    match original.map(|raw| raw.strip_prefix('\u{feff}').unwrap_or(raw)) {
        Some(body) if !body.trim().is_empty() => body,
        _ => "{}",
    }
}

fn preview(original: Option<String>, key: &Path) -> Result<FolderTrustPreview, String> {
    let mut root: Map<String, Value> =
        serde_json::from_str(settings_body(original.as_deref())).map_err(|err| err.to_string())?;
    let permissions = root
        .entry("permissions")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or("expected permissions object")?;
    let entries = permissions
        .entry("trustDirectories")
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or("expected permissions.trustDirectories array")?;
    entries.push(Value::String(key.to_string_lossy().into_owned()));
    let candidate = serde_json::to_string_pretty(&root).map_err(|err| err.to_string())? + "\n";
    Ok(FolderTrustPreview::new(original, candidate))
}
