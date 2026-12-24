//! Copilot home, transcript, hook, and optional telemetry path resolution.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use super::super::{AgentErr, Result};

const EVENTS_FILE: &str = "events.jsonl";

pub(super) fn copilot_home(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    home_from(|key| login_env.get(key).map(OsString::from))
}

pub(super) fn process_copilot_home() -> Option<PathBuf> {
    home_from(|key| crate::utils::env::var_os(key))
}

fn home_from(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let path = |key| non_empty_path(var(key).as_deref());
    path("COPILOT_HOME").or_else(|| path("HOME").map(|home| home.join(".copilot")))
}

pub(super) fn hooks_path(login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
    config_file_path(login_env, "RIMZ_COPILOT_HOOKS", "hooks/rimz.json", "hooks")
}

pub(super) fn settings_path(login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
    config_file_path(
        login_env,
        "RIMZ_COPILOT_SETTINGS",
        "settings.json",
        "settings",
    )
}

fn config_file_path(
    login_env: &BTreeMap<String, String>,
    override_key: &str,
    relative: &str,
    label: &str,
) -> Result<PathBuf> {
    if let Some(path) = non_empty_env_path(login_env, override_key) {
        return Ok(path);
    }
    copilot_home(login_env)
        .map(|home| home.join(relative))
        .ok_or_else(|| AgentErr::Install {
            agent: "copilot",
            reason: format!("$COPILOT_HOME and $HOME are not set; cannot resolve Copilot {label}"),
        })
}

pub(super) fn session_transcript_path(
    session_id: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    safe_session_component(session_id)?;
    Some(
        copilot_home(login_env)?
            .join("session-state")
            .join(session_id)
            .join(EVENTS_FILE),
    )
}

pub(super) fn validated_transcript_path(path: &Path, session_id: &str) -> Option<PathBuf> {
    safe_session_component(session_id)?;
    (path.file_name() == Some(OsStr::new(EVENTS_FILE))
        && path.parent().and_then(Path::file_name) == Some(OsStr::new(session_id)))
    .then(|| path.to_path_buf())
}

pub(super) fn otel_source(
    prior_path: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    if let Some(path) = prior_path.filter(|path| path.is_file()) {
        return Some(path.to_path_buf());
    }
    if let Some(path) = non_empty_env_path(login_env, "COPILOT_OTEL_FILE_EXPORTER_PATH") {
        return Some(path);
    }
    if otlp_only_config(
        login_env.get("OTEL_EXPORTER_OTLP_ENDPOINT").map(OsStr::new),
        login_env.get("COPILOT_OTEL_EXPORTER_TYPE").map(OsStr::new),
    ) {
        return None;
    }
    newest_direct_jsonl(&copilot_home(login_env)?.join("otel"))
}

pub(super) fn otlp_only_config(endpoint: Option<&OsStr>, exporter_type: Option<&OsStr>) -> bool {
    let exporter_type = exporter_type
        .and_then(OsStr::to_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    exporter_type.is_some_and(|value| !value.eq_ignore_ascii_case("file"))
        || (non_empty_path(endpoint).is_some()
            && !exporter_type.is_some_and(|value| value.eq_ignore_ascii_case("file")))
}

fn non_empty_env_path(login_env: &BTreeMap<String, String>, key: &str) -> Option<PathBuf> {
    non_empty_path(login_env.get(key).map(OsStr::new))
}

fn non_empty_path(raw: Option<&OsStr>) -> Option<PathBuf> {
    raw.filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn safe_session_component(session_id: &str) -> Option<()> {
    let mut components = Path::new(session_id).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(value)), None) if !value.is_empty() => Some(()),
        _ => None,
    }
}

fn newest_direct_jsonl(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            let metadata = entry.metadata().ok()?;
            (metadata.is_file() && path.extension() == Some(OsStr::new("jsonl")))
                .then(|| (metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH), path))
        })
        .max_by(|left, right| left.cmp(right))
        .map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn home_and_hook_precedence_ignore_empty_values() {
        assert_eq!(
            copilot_home(&env(&[
                ("COPILOT_HOME", "/alt/copilot"),
                ("HOME", "/home/user")
            ])),
            Some(PathBuf::from("/alt/copilot"))
        );
        assert_eq!(
            copilot_home(&env(&[("COPILOT_HOME", ""), ("HOME", "/home/user")])),
            Some(PathBuf::from("/home/user/.copilot"))
        );
        assert_eq!(
            hooks_path(&env(&[
                ("RIMZ_COPILOT_HOOKS", "/override/rimz.json"),
                ("COPILOT_HOME", "/alt/copilot"),
            ]))
            .unwrap(),
            PathBuf::from("/override/rimz.json")
        );
        assert_eq!(
            hooks_path(&env(&[("COPILOT_HOME", "/alt/copilot")])).unwrap(),
            PathBuf::from("/alt/copilot/hooks/rimz.json")
        );
        assert!(hooks_path(&env(&[("COPILOT_HOME", "")])).is_err());
        assert_eq!(
            settings_path(&env(&[
                ("RIMZ_COPILOT_SETTINGS", "/override/settings.json"),
                ("COPILOT_HOME", "/alt/copilot"),
            ]))
            .unwrap(),
            PathBuf::from("/override/settings.json")
        );
        assert_eq!(
            settings_path(&env(&[("COPILOT_HOME", "/alt/copilot")])).unwrap(),
            PathBuf::from("/alt/copilot/settings.json")
        );
        assert_eq!(
            settings_path(&env(&[("HOME", "/home/user")])).unwrap(),
            PathBuf::from("/home/user/.copilot/settings.json")
        );
        assert!(settings_path(&env(&[("COPILOT_HOME", "")])).is_err());
    }

    #[test]
    fn transcript_paths_require_one_safe_component_and_matching_native_parent() {
        let home_env = env(&[("COPILOT_HOME", "/alt/copilot")]);
        assert_eq!(
            session_transcript_path("session-1", &home_env),
            Some(PathBuf::from(
                "/alt/copilot/session-state/session-1/events.jsonl"
            ))
        );
        for unsafe_id in ["", ".", "..", "a/b", "/absolute"] {
            assert!(
                session_transcript_path(unsafe_id, &home_env).is_none(),
                "{unsafe_id}"
            );
        }

        let native = Path::new("/elsewhere/session-1/events.jsonl");
        assert_eq!(
            validated_transcript_path(native, "session-1"),
            Some(native.to_path_buf())
        );
        assert!(validated_transcript_path(native, "session-2").is_none());
        assert!(
            validated_transcript_path(Path::new("/elsewhere/session-1/other.jsonl"), "session-1")
                .is_none()
        );
    }

    #[test]
    fn otel_source_prefers_live_prior_then_explicit_then_newest_direct_jsonl() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("copilot");
        let otel = home.join("otel");
        std::fs::create_dir_all(otel.join("nested")).unwrap();
        let older = otel.join("older.jsonl");
        let newer = otel.join("newer.jsonl");
        std::fs::write(&older, "{}\n").unwrap();
        std::fs::write(&newer, "{}\n").unwrap();
        std::fs::write(otel.join("ignored.txt"), "{}\n").unwrap();
        std::fs::write(otel.join("nested/ignored.jsonl"), "{}\n").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&newer)
            .unwrap()
            .set_modified(UNIX_EPOCH + std::time::Duration::from_secs(2))
            .unwrap();

        let home_str = home.to_string_lossy();
        let base_env = env(&[("COPILOT_HOME", &home_str)]);
        let explicit_env = env(&[
            ("COPILOT_HOME", &home_str),
            ("COPILOT_OTEL_FILE_EXPORTER_PATH", "/explicit.jsonl"),
        ]);

        assert_eq!(otel_source(None, &base_env), Some(newer.clone()));
        assert_eq!(
            otel_source(None, &explicit_env),
            Some(PathBuf::from("/explicit.jsonl"))
        );
        assert_eq!(otel_source(Some(&older), &explicit_env), Some(older));
    }

    #[test]
    fn otlp_only_configuration_is_not_redirected_to_a_home_file() {
        assert!(otlp_only_config(Some(OsStr::new("http://otel")), None));
        assert!(otlp_only_config(None, Some(OsStr::new("otlp-http"))));
        assert!(!otlp_only_config(
            Some(OsStr::new("http://unused")),
            Some(OsStr::new("file"))
        ));
    }

    #[test]
    fn otel_source_respects_otlp_only_env_unless_live_prior_or_exporter_path_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("copilot");
        let otel = home.join("otel");
        std::fs::create_dir_all(&otel).unwrap();
        let home_file = otel.join("home.jsonl");
        let prior = dir.path().join("prior.jsonl");
        let missing_prior = dir.path().join("missing.jsonl");
        std::fs::write(&home_file, "{}\n").unwrap();
        std::fs::write(&prior, "{}\n").unwrap();

        let otlp_env = BTreeMap::from([
            (
                "COPILOT_HOME".to_owned(),
                home.to_string_lossy().into_owned(),
            ),
            (
                "OTEL_EXPORTER_OTLP_ENDPOINT".to_owned(),
                "http://otel".to_owned(),
            ),
        ]);
        assert_eq!(otel_source(None, &otlp_env), None);
        assert_eq!(otel_source(Some(&missing_prior), &otlp_env), None);
        assert_eq!(otel_source(Some(&prior), &otlp_env), Some(prior.clone()));

        let mut with_explicit = otlp_env.clone();
        with_explicit.insert(
            "COPILOT_OTEL_FILE_EXPORTER_PATH".to_owned(),
            "/explicit.jsonl".to_owned(),
        );
        assert_eq!(
            otel_source(None, &with_explicit),
            Some(PathBuf::from("/explicit.jsonl"))
        );
        assert_eq!(otel_source(Some(&prior), &with_explicit), Some(prior));
    }
}
