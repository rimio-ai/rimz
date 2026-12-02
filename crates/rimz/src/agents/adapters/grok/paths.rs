//! Grok Build 2.0.x unified per-user paths and `agent-host` transcript validation.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use crate::agents::capabilities::LaunchCapability;
use crate::agents::{AgentErr, Result};

pub(super) fn home_from(
    configured: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    configured
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.map(|home| PathBuf::from(home).join(".grok")))
}

fn home(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    super::GrokAdapter.config_home(login_env)
}

pub(super) fn agent_host_root(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    home(login_env).map(|home| home.join("agent-host"))
}

pub(super) fn sessions_root(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    agent_host_root(login_env).map(|dir| dir.join("sessions"))
}

pub(super) fn projects_root(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    agent_host_root(login_env).map(|dir| dir.join("projects"))
}

pub(super) fn valid_session_id(session_id: &str) -> bool {
    if session_id.is_empty()
        || session_id != session_id.trim()
        || session_id.contains(['/', '\\', '\0'])
    {
        return false;
    }
    let mut components = Path::new(session_id).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

pub(super) fn session_dir(
    session_id: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let session_id = session_id.trim();
    if !valid_session_id(session_id) {
        return None;
    }
    Some(sessions_root(login_env)?.join(session_id))
}

pub(super) fn auth_path(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    login_env
        .get("GROK_AUTH_PATH")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| home(login_env).map(|home| home.join("auth.json")))
}

pub(super) fn locate_binary(login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    if let Some(path) = login_env.get("PATH") {
        if let Ok(found) = which::which_in("grok", Some(path), ".") {
            return Some(found);
        }
    } else if let Some(found) = crate::agents::locate_binary(&super::GROK_DESCRIPTOR) {
        return Some(found);
    }
    // The installer writes `~/.grok/bin/grok` whatever `GROK_HOME` says, so a named
    // account's home has no `bin`.
    let install_home = home_from(None, login_env.get("HOME").map(std::ffi::OsStr::new));
    home(login_env)
        .into_iter()
        .chain(install_home)
        .map(|home| home.join("bin/grok"))
        .find(|path| path.is_file())
}

pub(super) fn hooks_path(login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("RIMZ_GROK_HOOKS").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    let Some(dir) = home(login_env) else {
        return Err(AgentErr::Install {
            agent: "grok",
            reason: "$GROK_HOME and $HOME are not set; cannot resolve Grok hooks".to_owned(),
        });
    };
    if !dir.is_absolute() {
        return Err(AgentErr::Install {
            agent: "grok",
            reason: format!("GROK_HOME must be absolute (got {})", dir.display()),
        });
    }
    Ok(dir.join("hooks/rimz.json"))
}

/// Accept only a root session's unified transcript at
/// `$GROK_HOME/agent-host/projects/<slug>/agent-transcripts/<id>/<id>.jsonl`.
pub(super) fn validate_transcript(
    path: &Path,
    session_id: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    validate_transcript_under(path, session_id, &projects_root(login_env)?)
}

pub(super) fn validate_transcript_under(
    path: &Path,
    session_id: &str,
    projects_dir: &Path,
) -> Option<PathBuf> {
    let session_id = session_id.trim();
    if !valid_session_id(session_id)
        || !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || !matches_root_transcript_shape(path, session_id)
    {
        return None;
    }
    let canonical_path = path.canonicalize().ok()?;
    let canonical_projects = projects_dir.canonicalize().ok()?;
    if !canonical_path.is_file() {
        return None;
    }
    let relative = canonical_path.strip_prefix(&canonical_projects).ok()?;
    let parts = relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let expected_name = format!("{session_id}.jsonl");
    (parts.len() == 4
        && !parts[0].is_empty()
        && parts[1] == "agent-transcripts"
        && parts[2] == session_id
        && parts[3] == expected_name)
        .then_some(canonical_path)
}

fn matches_root_transcript_shape(path: &Path, session_id: &str) -> bool {
    let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
        return false;
    };
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(grandparent) = parent.parent() else {
        return false;
    };
    file_name.strip_suffix(".jsonl") == Some(session_id)
        && parent.file_name().and_then(|value| value.to_str()) == Some(session_id)
        && grandparent.file_name().and_then(|value| value.to_str()) == Some("agent-transcripts")
}

/// Whether `path` has the root transcript filename `<id>/<id>.jsonl` directly
/// under `agent-transcripts/` (excluding `subagents/` children).
pub(super) fn is_root_transcript_path(path: &Path) -> bool {
    let Some(session_id) = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|value| value.to_str())
    else {
        return false;
    };
    valid_session_id(session_id) && matches_root_transcript_shape(path, session_id)
}

/// Extract `(agent_host_dir, session_id)` from a unified root transcript path
/// `.../<agent-host>/projects/<slug>/agent-transcripts/<id>/<id>.jsonl`.
pub(super) fn agent_host_from_transcript(path: &Path) -> Option<(PathBuf, String)> {
    let session_id = path.file_name()?.to_str()?.strip_suffix(".jsonl")?;
    if !valid_session_id(session_id) || !matches_root_transcript_shape(path, session_id) {
        return None;
    }
    let slug_dir = path.parent()?.parent()?.parent()?;
    let projects_dir = slug_dir.parent()?;
    if projects_dir.file_name().and_then(|value| value.to_str()) != Some("projects") {
        return None;
    }
    Some((projects_dir.parent()?.to_path_buf(), session_id.to_owned()))
}

/// Extract `<agent-host>` from a session directory `.../<agent-host>/sessions/<id>`.
pub(super) fn agent_host_from_session_dir(session_dir: &Path) -> Option<PathBuf> {
    let sessions_dir = session_dir.parent()?;
    (sessions_dir.file_name().and_then(|value| value.to_str()) == Some("sessions"))
        .then(|| sessions_dir.parent().map(Path::to_path_buf))
        .flatten()
}

/// Encode a workspace path into Grok's `<workspace-slug>` directory name
/// (leading `/` stripped, path separators replaced by `-`).
pub(super) fn workspace_slug(workspace: &Path) -> Option<String> {
    let raw = workspace.to_str()?;
    let stripped = raw.trim_start_matches(['/', '\\']);
    if stripped.is_empty() {
        return None;
    }
    Some(stripped.replace(['/', '\\'], "-"))
}

pub(super) fn resolve_transcript(
    session_id: &str,
    current: Option<&Path>,
    prior: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    current
        .and_then(|path| validate_transcript(path, session_id, login_env))
        .or_else(|| prior.and_then(|path| validate_transcript(path, session_id, login_env)))
        .or_else(|| transcript_for_session_under(&projects_root(login_env)?, session_id, None))
}

/// Find and validate `<session_id>.jsonl` directly under `projects_dir`, trying
/// `preferred_workspace`'s slug first before scanning sibling project slugs.
pub(super) fn transcript_for_session_under(
    projects_dir: &Path,
    session_id: &str,
    preferred_workspace: Option<&Path>,
) -> Option<PathBuf> {
    let session_id = session_id.trim();
    if !valid_session_id(session_id) {
        return None;
    }
    let file_name = format!("{session_id}.jsonl");
    if let Some(slug) = preferred_workspace.and_then(workspace_slug) {
        let direct = projects_dir
            .join(slug)
            .join("agent-transcripts")
            .join(session_id)
            .join(&file_name);
        if let Some(valid) = validate_transcript_under(&direct, session_id, projects_dir) {
            return Some(valid);
        }
    }
    let mut slugs = std::fs::read_dir(projects_dir)
        .ok()?
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    slugs.sort();
    slugs.into_iter().find_map(|slug_dir| {
        let candidate = slug_dir
            .join("agent-transcripts")
            .join(session_id)
            .join(&file_name);
        validate_transcript_under(&candidate, session_id, projects_dir)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_validation_rejects_empty_and_path_traversal() {
        assert!(valid_session_id("019d0000-0000-7000-8000-000000000001"));
        assert!(valid_session_id("session-1"));
        for invalid in ["", " ", ".", "..", "a/b", "a\\b", "/abs", " s1", "s1\0x"] {
            assert!(!valid_session_id(invalid), "must reject `{invalid:?}`");
        }
        let env = BTreeMap::from([("GROK_HOME".to_owned(), "/tmp/grok".to_owned())]);
        assert_eq!(
            session_dir("session-1", &env),
            Some(PathBuf::from("/tmp/grok/agent-host/sessions/session-1"))
        );
        assert!(session_dir("..", &env).is_none());
        assert!(session_dir("a/b", &env).is_none());
        assert!(session_dir("", &env).is_none());
    }

    #[test]
    fn transcript_validation_accepts_root_and_rejects_traversal_and_subagents() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join(".grok");
        let projects = home.join("agent-host/projects");
        let root_transcript =
            projects.join("workspace-project/agent-transcripts/session-1/session-1.jsonl");
        std::fs::create_dir_all(root_transcript.parent().unwrap()).unwrap();
        std::fs::write(&root_transcript, "").unwrap();

        let subagent_nested = projects
            .join("workspace-project/agent-transcripts/session-1/subagents/child-1/child-1.jsonl");
        std::fs::create_dir_all(subagent_nested.parent().unwrap()).unwrap();
        std::fs::write(&subagent_nested, "").unwrap();

        let subagent_flat =
            projects.join("workspace-project/agent-transcripts/session-1/subagents/child-1.jsonl");
        std::fs::write(&subagent_flat, "").unwrap();

        let mismatched_file =
            projects.join("workspace-project/agent-transcripts/session-1/other.jsonl");
        std::fs::write(&mismatched_file, "").unwrap();

        let canonical = root_transcript.canonicalize().unwrap();
        assert_eq!(
            validate_transcript_under(&root_transcript, "session-1", &projects),
            Some(canonical.clone())
        );
        assert!(validate_transcript_under(&root_transcript, "session-2", &projects).is_none());
        assert!(validate_transcript_under(&subagent_nested, "child-1", &projects).is_none());
        assert!(validate_transcript_under(&subagent_flat, "child-1", &projects).is_none());
        assert!(validate_transcript_under(&mismatched_file, "session-1", &projects).is_none());
        assert!(
            validate_transcript_under(&home.join("auth.json"), "session-1", &projects).is_none()
        );

        // Reject lexical `..` components even when they would normalize back inside `projects`.
        let traversal = projects
            .join("workspace-project/agent-transcripts/session-1/../session-1/session-1.jsonl");
        assert!(validate_transcript_under(&traversal, "session-1", &projects).is_none());

        // Reject relative paths.
        assert!(
            validate_transcript_under(
                Path::new("workspace-project/agent-transcripts/session-1/session-1.jsonl"),
                "session-1",
                &projects
            )
            .is_none()
        );

        assert_eq!(
            agent_host_from_transcript(&canonical),
            Some((
                home.join("agent-host").canonicalize().unwrap(),
                "session-1".to_owned()
            ))
        );
        assert!(agent_host_from_transcript(&subagent_nested).is_none());
        assert_eq!(
            transcript_for_session_under(
                &projects,
                "session-1",
                Some(Path::new("/workspace/project"))
            ),
            Some(canonical.clone())
        );

        let login_env =
            BTreeMap::from([("GROK_HOME".to_owned(), home.to_string_lossy().into_owned())]);
        assert_eq!(
            resolve_transcript("session-1", Some(&root_transcript), None, &login_env),
            Some(canonical.clone())
        );
        assert_eq!(
            resolve_transcript("session-1", None, Some(&root_transcript), &login_env),
            Some(canonical.clone())
        );
        assert_eq!(
            resolve_transcript("session-1", None, None, &login_env),
            Some(canonical)
        );
        assert_eq!(
            resolve_transcript("missing-session", None, None, &login_env),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn locate_binary_prefers_login_path_then_grok_home_bin_then_install_home() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let path_bin = temp.path().join("path-bin");
        let grok_home = temp.path().join("grok-home");
        let home_bin = grok_home.join("bin");
        std::fs::create_dir_all(&path_bin).unwrap();
        std::fs::create_dir_all(&home_bin).unwrap();

        let path_grok = path_bin.join("grok");
        let home_grok = home_bin.join("grok");
        for bin in [&path_grok, &home_grok] {
            std::fs::write(bin, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let env = BTreeMap::from([
            ("PATH".to_owned(), path_bin.to_string_lossy().into_owned()),
            (
                "GROK_HOME".to_owned(),
                grok_home.to_string_lossy().into_owned(),
            ),
        ]);
        assert_eq!(locate_binary(&env), Some(path_grok));

        let empty_path_env = BTreeMap::from([
            ("PATH".to_owned(), String::new()),
            (
                "GROK_HOME".to_owned(),
                grok_home.to_string_lossy().into_owned(),
            ),
        ]);
        assert_eq!(locate_binary(&empty_path_env), Some(home_grok.clone()));

        std::fs::remove_file(&home_grok).unwrap();
        std::fs::create_dir(&home_grok).unwrap();
        assert_eq!(locate_binary(&empty_path_env), None);

        // A named account's home has no `bin`: the install under `$HOME/.grok` answers.
        let user_home = temp.path().join("user");
        let install_grok = user_home.join(".grok/bin/grok");
        std::fs::create_dir_all(install_grok.parent().unwrap()).unwrap();
        std::fs::write(&install_grok, "#!/bin/sh\nexit 0\n").unwrap();
        let named_env = BTreeMap::from([
            ("PATH".to_owned(), String::new()),
            (
                "GROK_HOME".to_owned(),
                grok_home.to_string_lossy().into_owned(),
            ),
            ("HOME".to_owned(), user_home.to_string_lossy().into_owned()),
        ]);
        assert_eq!(locate_binary(&named_env), Some(install_grok));
    }
}
