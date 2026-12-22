use std::path::{Path, PathBuf};

use crate::StatePaths;
use crate::ids::{AgentKind, AgentSessionId, PaneId, WorkspaceId};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ReleaseReport {
    pub released_scopes: usize,
    pub dropped_entries: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ReleaseFrozenErr {
    #[error("releasing frozen agent scope: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Record(#[from] crate::store::hibernate::HibernateRecordErr),
}

pub fn release_frozen(paths: &StatePaths) -> Result<ReleaseReport, ReleaseFrozenErr> {
    Ok(release_frozen_in_with_runtime(paths, None, Path::new("/sys/fs/cgroup"))?.0)
}

pub(super) type StrippedLegacy = (PaneId, AgentKind, AgentSessionId);

pub(super) fn release_frozen_returning_stripped(
    paths: &StatePaths,
    runtime: Option<&crate::RuntimePaths>,
) -> Result<(ReleaseReport, Vec<StrippedLegacy>), ReleaseFrozenErr> {
    release_frozen_in_with_runtime(paths, runtime, Path::new("/sys/fs/cgroup"))
}

pub fn release_frozen_if_legacy(paths: &StatePaths) -> Result<ReleaseReport, ReleaseFrozenErr> {
    if !crate::store::hibernate::read_with_legacy(paths).is_some_and(|(_, has_legacy)| has_legacy) {
        return Ok(ReleaseReport::default());
    }
    release_frozen(paths)
}

#[cfg(test)]
pub(super) fn release_frozen_in(
    paths: &StatePaths,
    root: &Path,
) -> Result<ReleaseReport, ReleaseFrozenErr> {
    Ok(release_frozen_in_with_runtime(paths, None, root)?.0)
}

fn release_frozen_in_with_runtime(
    paths: &StatePaths,
    runtime: Option<&crate::RuntimePaths>,
    root: &Path,
) -> Result<(ReleaseReport, Vec<StrippedLegacy>), ReleaseFrozenErr> {
    let released_scopes = if cfg!(target_os = "linux") {
        release_workspace_scopes_in(root, &paths.workspace_id)?
    } else {
        0
    };
    let (dropped_entries, stripped) = drop_legacy_and_nudge(paths, runtime)?;
    Ok((
        ReleaseReport {
            released_scopes,
            dropped_entries,
        },
        stripped,
    ))
}

fn drop_legacy_and_nudge(
    paths: &StatePaths,
    runtime: Option<&crate::RuntimePaths>,
) -> Result<(usize, Vec<StrippedLegacy>), ReleaseFrozenErr> {
    let mut stripped = Vec::new();
    let dropped_entries =
        crate::store::hibernate::drop_legacy_entries(paths, |pane, kind, agent_id| {
            stripped.push((pane, kind, agent_id));
        })?;
    if stripped.is_empty() {
        return Ok((dropped_entries, stripped));
    }
    let owned_runtime;
    let runtime = match runtime {
        Some(rt) => Some(rt),
        None => {
            owned_runtime = crate::RuntimePaths::for_workspace(paths.workspace_id.clone()).ok();
            owned_runtime.as_ref()
        }
    };
    if let Some(runtime) = runtime {
        for (pane, _, _) in &stripped {
            if !super::is_pane_marked_closing(paths, pane) {
                let _ = super::nudge_wrapper_control_socket(runtime, pane, b'w');
            }
        }
    }
    Ok((dropped_entries, stripped))
}

fn release_workspace_scopes_in(
    root: &Path,
    workspace: &WorkspaceId,
) -> Result<usize, std::io::Error> {
    #[cfg(unix)]
    let uid = nix::unistd::Uid::current().as_raw();
    #[cfg(not(unix))]
    {
        let _ = (root, workspace);
        return Ok(0);
    }
    #[cfg(unix)]
    {
        let slice = user_app_slice_in(root, uid);
        let read_dir = match std::fs::read_dir(&slice) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error),
        };
        let prefix = scope_prefix(workspace);
        let mut released = 0;
        for entry in read_dir.flatten() {
            let matches = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".scope"));
            if !matches {
                continue;
            }
            let scope = entry.path();
            if !scope_is_frozen(&scope)? {
                continue;
            }
            match std::fs::write(scope.join("cgroup.freeze"), b"0") {
                Ok(()) => released += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(released)
    }
}

fn scope_is_frozen(scope: &Path) -> Result<bool, std::io::Error> {
    match std::fs::read_to_string(scope.join("cgroup.freeze")) {
        Ok(value) if value.trim() == "1" => return Ok(true),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match std::fs::read_to_string(scope.join("cgroup.events")) {
        Ok(events) => Ok(events.lines().any(|line| line.trim() == "frozen 1")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn user_app_slice_in(root: &Path, uid: u32) -> PathBuf {
    root.join(format!(
        "user.slice/user-{uid}.slice/user@{uid}.service/app.slice"
    ))
}

fn scope_prefix(workspace: &WorkspaceId) -> String {
    let id: String = workspace
        .as_str()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("rimz-agent-{id}-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Timestamp;

    fn fake_slice(root: &Path) -> PathBuf {
        let uid = nix::unistd::Uid::current().as_raw();
        user_app_slice_in(root, uid)
    }

    fn write_frozen_scope(slice: &Path, name: &str, frozen: bool) -> PathBuf {
        let dir = slice.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let bit = if frozen { "1" } else { "0" };
        std::fs::write(dir.join("cgroup.freeze"), bit).unwrap();
        std::fs::write(
            dir.join("cgroup.events"),
            format!("populated 1\nfrozen {bit}\n"),
        )
        .unwrap();
        dir
    }

    fn write_record(paths: &StatePaths, entries: serde_json::Value) {
        std::fs::create_dir_all(paths.hibernation.parent().unwrap()).unwrap();
        let payload = serde_json::json!({
            "version": 1,
            "entries": entries,
        });
        std::fs::write(&paths.hibernation, serde_json::to_vec(&payload).unwrap()).unwrap();
    }

    fn legacy_frozen_entry(id: &str, pane: &str, scope: &Path) -> serde_json::Value {
        serde_json::json!({
            "kind": "claude",
            "agent_id": id,
            "pane_id": pane,
            "scope": scope,
            "provider_pid": 4242,
            "frozen_at": Timestamp::from_second(1_700_000_000).unwrap(),
            "reclaimed_bytes": 4096,
            "anon_at_freeze": 8192,
            "step": 2,
            "wake_error": null,
        })
    }

    fn unloaded_entry_json(id: &str, pane: &str) -> serde_json::Value {
        serde_json::json!({
            "kind": "claude",
            "agent_id": id,
            "pane_id": pane,
            "scope": "",
            "provider_pid": 0,
            "frozen_at": Timestamp::from_second(1_700_000_000).unwrap(),
            "reclaimed_bytes": 65_536,
            "wake_error": null,
            "stage": "unloaded",
            "unloaded_at": Timestamp::from_second(1_700_000_100).unwrap(),
            "wrapper_pid": 9001,
            "wrapper_start": "123456",
        })
    }

    fn fixture() -> (tempfile::TempDir, StatePaths, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let id = WorkspaceId::from_project_root(dir.path());
        let paths = StatePaths::under(id, dir.path()).unwrap();
        let slice = fake_slice(dir.path());
        std::fs::create_dir_all(&slice).unwrap();
        (dir, paths, slice)
    }

    #[test]
    fn releases_recorded_frozen_scope_and_drops_entry() {
        let (dir, paths, slice) = fixture();
        let scope = write_frozen_scope(
            &slice,
            &format!("{}one.scope", scope_prefix(&paths.workspace_id)),
            true,
        );
        write_record(
            &paths,
            serde_json::json!([legacy_frozen_entry("sess-1", "tmux:%1", &scope)]),
        );

        let report = release_frozen_in(&paths, dir.path()).unwrap();
        assert_eq!(
            report,
            ReleaseReport {
                released_scopes: 1,
                dropped_entries: 1,
            }
        );
        assert_eq!(
            std::fs::read_to_string(scope.join("cgroup.freeze")).unwrap(),
            "0"
        );
        let wire: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.hibernation).unwrap()).unwrap();
        assert_eq!(wire["version"], 1);
        assert_eq!(wire["entries"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn releases_unrecorded_frozen_scope() {
        let (dir, paths, slice) = fixture();
        let scope = write_frozen_scope(
            &slice,
            &format!("{}orphan.scope", scope_prefix(&paths.workspace_id)),
            true,
        );

        let report = release_frozen_in(&paths, dir.path()).unwrap();
        assert_eq!(
            report,
            ReleaseReport {
                released_scopes: 1,
                dropped_entries: 0,
            }
        );
        assert_eq!(
            std::fs::read_to_string(scope.join("cgroup.freeze")).unwrap(),
            "0"
        );
        assert!(!paths.hibernation.exists());
    }

    #[test]
    fn leaves_another_workspaces_scope_alone() {
        let (dir, paths, slice) = fixture();
        let own = write_frozen_scope(
            &slice,
            &format!("{}own.scope", scope_prefix(&paths.workspace_id)),
            true,
        );
        let other = write_frozen_scope(&slice, "rimz-agent-other-room-1.scope", true);
        let helper = write_frozen_scope(&slice, "rimz-helper-1.scope", true);

        let report = release_frozen_in(&paths, dir.path()).unwrap();
        assert_eq!(report.released_scopes, 1);
        assert_eq!(
            std::fs::read_to_string(own.join("cgroup.freeze")).unwrap(),
            "0"
        );
        assert_eq!(
            std::fs::read_to_string(other.join("cgroup.freeze")).unwrap(),
            "1"
        );
        assert_eq!(
            std::fs::read_to_string(helper.join("cgroup.freeze")).unwrap(),
            "1"
        );
    }

    #[test]
    fn drops_legacy_entry_when_scope_is_already_gone() {
        let (dir, paths, slice) = fixture();
        let gone = slice.join(format!("{}gone.scope", scope_prefix(&paths.workspace_id)));
        write_record(
            &paths,
            serde_json::json!([legacy_frozen_entry("sess-gone", "tmux:%2", &gone)]),
        );

        let report = release_frozen_in(&paths, dir.path()).unwrap();
        assert_eq!(
            report,
            ReleaseReport {
                released_scopes: 0,
                dropped_entries: 1,
            }
        );
        let wire: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&paths.hibernation).unwrap()).unwrap();
        assert!(wire["entries"].as_array().unwrap().is_empty());
    }

    #[test]
    fn mixed_record_releases_frozen_and_preserves_unloaded_untouched() {
        let (dir, paths, slice) = fixture();
        let scope = write_frozen_scope(
            &slice,
            &format!("{}mix.scope", scope_prefix(&paths.workspace_id)),
            true,
        );
        let stripped = serde_json::json!({
            "kind": "claude",
            "agent_id": "sess-stripped",
            "pane_id": "tmux:%4",
            "scope": "",
            "provider_pid": 0,
            "frozen_at": Timestamp::from_second(1_700_000_000).unwrap(),
            "reclaimed_bytes": 0,
        });
        let unloaded = unloaded_entry_json("sess-unloaded", "tmux:%3");
        write_record(
            &paths,
            serde_json::json!([
                legacy_frozen_entry("sess-frozen", "tmux:%1", &scope),
                unloaded,
                stripped,
            ]),
        );

        let report = release_frozen_in(&paths, dir.path()).unwrap();
        assert_eq!(
            report,
            ReleaseReport {
                released_scopes: 1,
                dropped_entries: 2,
            }
        );
        assert_eq!(
            std::fs::read_to_string(scope.join("cgroup.freeze")).unwrap(),
            "0"
        );
        let surviving = crate::store::hibernate::read(&paths);
        assert_eq!(surviving.len(), 1);
        assert_eq!(surviving[0].agent_id.as_str(), "sess-unloaded");
        assert_eq!(
            surviving[0].stage,
            crate::store::hibernate::Stage::Hibernating
        );
        assert_eq!(surviving[0].wrapper_pid, Some(9001));
        assert_eq!(surviving[0].wrapper_start.as_deref(), Some("123456"));
        assert_eq!(surviving[0].reclaimed_bytes, 65_536);
        assert_eq!(
            surviving[0].since,
            Timestamp::from_second(1_700_000_100).unwrap()
        );
    }

    #[test]
    fn leaves_unfrozen_scope_untouched_and_clean_room_writes_nothing() {
        let (dir, paths, slice) = fixture();
        let unfrozen = write_frozen_scope(
            &slice,
            &format!("{}live.scope", scope_prefix(&paths.workspace_id)),
            false,
        );
        let unloaded = unloaded_entry_json("sess-unloaded", "tmux:%3");
        write_record(&paths, serde_json::json!([unloaded]));
        let before_bytes = std::fs::read(&paths.hibernation).unwrap();

        let report = release_frozen_in(&paths, dir.path()).unwrap();
        assert_eq!(report, ReleaseReport::default());
        assert_eq!(
            std::fs::read_to_string(unfrozen.join("cgroup.freeze")).unwrap(),
            "0"
        );
        assert_eq!(std::fs::read(&paths.hibernation).unwrap(), before_bytes);
    }
}
