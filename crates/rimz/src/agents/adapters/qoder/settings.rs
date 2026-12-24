use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::agents::capabilities::LaunchBlocker;

fn read_layer(path: PathBuf) -> Option<(String, Value)> {
    let bytes = std::fs::read(&path).ok()?;
    let value: Value = crate::agents::jsonc::from_slice(&bytes).ok()?;
    Some((path.display().to_string(), value))
}

fn read_settings_arg(cwd: &Path, raw: &str) -> Option<(String, Value)> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let value: Value = crate::agents::jsonc::from_slice(trimmed.as_bytes()).ok()?;
        Some(("--settings".to_owned(), value))
    } else if !raw.is_empty() {
        read_layer(cwd.join(raw))
    } else {
        None
    }
}

pub(super) fn hook_blocker(
    cwd: &Path,
    env: &BTreeMap<String, String>,
    argv: &[String],
) -> Option<LaunchBlocker> {
    for key in ["QODER_CLI_HOME", "QODER_CONFIG_DIR_NAME"] {
        if env.contains_key(key) {
            return Some(LaunchBlocker(format!(
                "Qoder's {key} selects a different hook home; unset {key} and use QODER_CONFIG_DIR instead"
            )));
        }
    }
    let mut settings_arg = None;
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if matches!(arg.as_str(), "-i" | "--prompt-interactive") {
            args.next();
        } else if arg == "--config-dir" || arg.starts_with("--config-dir=") {
            return Some(LaunchBlocker(String::from(
                "Qoder's --config-dir selects a different hook home; remove --config-dir and use QODER_CONFIG_DIR instead",
            )));
        } else if arg == "--settings" {
            if let Some(value) = args.next() {
                settings_arg = Some(value.as_str());
            }
        } else if let Some(value) = arg.strip_prefix("--settings=") {
            settings_arg = Some(value);
        }
    }
    let user_layer = super::install::settings_path(env).ok().and_then(read_layer);
    let trusted = super::folder_trust::is_trusted(cwd, user_layer.as_ref().map(|(_, value)| value));
    let mut layers = Vec::new();
    if let Some(layer) = user_layer {
        layers.push(layer);
    }
    if trusted {
        layers.extend(
            [
                cwd.join(".qoder/settings.json"),
                cwd.join(".qoder/settings.local.json"),
            ]
            .into_iter()
            .filter_map(read_layer),
        );
    }
    if let Some(layer) = settings_arg.and_then(|raw| read_settings_arg(cwd, raw)) {
        layers.push(layer);
    }
    for (pointer, setting, disabled, fix) in [
        ("/disableAllHooks", "disableAllHooks", true, "false"),
        ("/hooksConfig/enabled", "hooksConfig.enabled", false, "true"),
    ] {
        if let Some((source, value)) = layers
            .iter()
            .rev()
            .find(|(_, value)| value.pointer(pointer).is_some())
            && value.pointer(pointer).and_then(Value::as_bool) == Some(disabled)
        {
            return Some(LaunchBlocker(format!(
                "Qoder hooks are disabled by {setting} in {source}; set {setting} to {fix} there so RimZ can track turns and prompts"
            )));
        }
    }
    None
}
