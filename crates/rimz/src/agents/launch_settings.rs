use std::path::{Path, PathBuf};

pub(in crate::agents) fn merge_settings(
    cwd: &Path,
    artifact_dir: &Path,
    args: &mut Vec<String>,
    pending: Option<&crate::agents::skills::LaunchSettingsArtifact>,
    private_inline: bool,
    merge: impl FnOnce(
        &mut serde_json::Map<String, serde_json::Value>,
    ) -> std::result::Result<(), String>,
) -> std::result::Result<
    Option<crate::agents::skills::LaunchSettingsArtifact>,
    crate::agents::skills::LaunchSettingsErr,
> {
    use crate::agents::skills::LaunchSettingsErr;
    let matcher = crate::agents::PresetArgMatcher::Flag(vec!["--settings".into()]);
    let value = matcher
        .occurrences(args)
        .into_iter()
        .last()
        .map(|item| item.value);
    let pending = pending.filter(|(path, _, _)| {
        value
            .as_deref()
            .is_some_and(|value| path == Path::new(value))
    });
    let inline = |value: &str| {
        let value = value.strip_prefix('\u{feff}').unwrap_or(value);
        value.trim_start().starts_with('{')
    };
    let path = value
        .as_deref()
        .filter(|value| !inline(value))
        .map(|value| cwd.join(value))
        .unwrap_or_else(|| PathBuf::from("--settings"));
    let source_path = pending.map_or(&path, |(_, _, source)| source).clone();
    let invalid = |reason: String| LaunchSettingsErr::Settings {
        path: source_path.clone(),
        reason,
    };
    let private = value
        .as_ref()
        .is_some_and(|value| private_inline || pending.is_some() || !inline(value));
    let mut settings: serde_json::Value = match (value, pending) {
        (_, Some((_, settings, _))) => settings.clone(),
        (Some(value), None) => {
            let bytes = if inline(&value) {
                value.into_bytes()
            } else {
                std::fs::read(&path).map_err(|error| invalid(error.to_string()))?
            };
            crate::agents::jsonc::from_slice(&bytes)
                .map_err(|error| invalid(format!("invalid JSON: {error}")))?
        }
        (None, None) => serde_json::json!({}),
    };
    let object = settings
        .as_object_mut()
        .ok_or_else(|| invalid("expected a JSON object".into()))?;
    merge(object).map_err(invalid)?;
    matcher.remove_occurrences(args);
    if private {
        use sha2::{Digest, Sha256};
        let digest = hex::encode(Sha256::digest(settings.to_string().as_bytes()));
        let path = artifact_dir.join(format!("settings.{digest}.json"));
        args.extend(["--settings".into(), path.display().to_string()]);
        return Ok(Some((path, settings, source_path)));
    }
    args.extend(["--settings".into(), settings.to_string()]);
    Ok(None)
}

pub(in crate::agents) fn union_settings_array(
    object: &mut serde_json::Map<String, serde_json::Value>,
    section: &str,
    key: &str,
    additions: impl IntoIterator<Item = String>,
) -> std::result::Result<(), String> {
    let section_value = object
        .entry(section)
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .ok_or_else(|| format!("{section} must be an object"))?;
    let values = section_value
        .entry(key)
        .or_insert_with(|| serde_json::json!([]))
        .as_array_mut()
        .ok_or_else(|| format!("{section}.{key} must be an array"))?;
    values.extend(additions.into_iter().map(serde_json::Value::String));
    let mut unique = Vec::new();
    values.retain(|value| {
        if unique.contains(value) {
            return false;
        }
        unique.push(value.clone());
        true
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_artifact_in_a_relative_directory_keeps_its_source_and_stays_private() {
        let cwd = tempfile::tempdir().unwrap();
        let source = cwd.path().join("user.json");
        std::fs::write(&source, r#"{"model": "opus"}"#).unwrap();
        for artifact_dir in ["run", "{run}"] {
            let artifact_dir = Path::new(artifact_dir);
            let mut args = vec!["--settings".into(), source.display().to_string()];
            let pending =
                merge_settings(cwd.path(), artifact_dir, &mut args, None, false, |_| Ok(()))
                    .unwrap();
            let (path, settings, named) = merge_settings(
                cwd.path(),
                artifact_dir,
                &mut args,
                pending.as_ref(),
                false,
                |object| {
                    object.insert("added".into(), true.into());
                    Ok(())
                },
            )
            .unwrap()
            .expect("a pending artifact stays private");
            assert_eq!(named, source, "{artifact_dir:?}");
            assert_eq!(
                settings,
                serde_json::json!({"model": "opus", "added": true})
            );
            assert_eq!(args, ["--settings".to_owned(), path.display().to_string()]);
        }
    }
}
