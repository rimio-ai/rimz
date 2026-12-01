//! Claude remote-control host liveness from the bridge pointer.
//!
//! `claude remote-control` records the process serving a project root in
//! `<config>/projects/<project>/bridge-pointer.json`, carrying the pid and the
//! kernel start token that distinguishes it from a recycled pid. Reading that
//! pointer turns host health from "a pane with the right title still exists"
//! into evidence about the process that actually serves the room.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::agents::runtime_control::RuntimeControlLiveness;
use crate::proc::ProcessLiveness;

use super::local_sessions::project_directory_names;
use super::spend::claude_config_dirs_from;

const POINTER_FILE: &str = "bridge-pointer.json";

#[derive(Debug, Deserialize)]
struct BridgePointer {
    pid: Option<u32>,
    #[serde(rename = "procStart")]
    proc_start: Option<String>,
}

/// Every config root's pointer for `project_root`, in discovery order.
fn pointer_paths(
    project_root: &Path,
    login_env: &std::collections::BTreeMap<String, String>,
) -> Vec<PathBuf> {
    pointer_paths_under(
        &claude_config_dirs_from(login_env),
        project_root,
        project_directory_names,
    )
}

fn pointer_paths_under(
    config_dirs: &[PathBuf],
    project_root: &Path,
    names: impl FnOnce(&Path) -> Vec<String>,
) -> Vec<PathBuf> {
    let projects = names(project_root);
    config_dirs
        .iter()
        .flat_map(|config| {
            projects
                .iter()
                .map(|project| config.join("projects").join(project).join(POINTER_FILE))
        })
        .collect()
}

/// Probe the host serving `project_root`. The first readable pointer decides;
/// a pointer that names a dead process reports `Down` rather than falling
/// through to another config root, because that pointer is the live answer.
pub fn probe(
    project_root: &Path,
    login_env: &std::collections::BTreeMap<String, String>,
) -> RuntimeControlLiveness {
    probe_with(
        project_root,
        login_env,
        crate::proc::process_liveness,
        crate::workspace::record::project_root_allows_host_maintenance(project_root),
    )
}

fn probe_with(
    project_root: &Path,
    login_env: &std::collections::BTreeMap<String, String>,
    mut liveness: impl FnMut(u32, Option<&str>) -> ProcessLiveness,
    host_maintenance_allowed: bool,
) -> RuntimeControlLiveness {
    for path in pointer_paths(project_root, login_env) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(pointer) = serde_json::from_str::<BridgePointer>(&text) else {
            tracing::debug!(
                path = %path.display(),
                "Claude bridge pointer did not parse; treating the host as down",
            );
            return RuntimeControlLiveness::Down;
        };
        return liveness_from(&pointer, &mut liveness, host_maintenance_allowed);
    }
    RuntimeControlLiveness::Unknown
}

fn liveness_from(
    pointer: &BridgePointer,
    liveness: &mut impl FnMut(u32, Option<&str>) -> ProcessLiveness,
    host_maintenance_allowed: bool,
) -> RuntimeControlLiveness {
    let Some(pid) = pointer.pid else {
        return RuntimeControlLiveness::Down;
    };
    match liveness(pid, pointer.proc_start.as_deref()) {
        ProcessLiveness::Live => RuntimeControlLiveness::Up,
        ProcessLiveness::Dead => {
            if cfg!(target_os = "linux") && !host_maintenance_allowed {
                RuntimeControlLiveness::Unknown
            } else {
                RuntimeControlLiveness::Down
            }
        }
        ProcessLiveness::ForeignNamespace => RuntimeControlLiveness::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pointer(json: &str) -> BridgePointer {
        serde_json::from_str(json).expect("pointer")
    }

    #[test]
    fn a_live_pid_with_a_matching_start_token_is_up() {
        let recorded = pointer(r#"{"pid": 42, "procStart": "440836208"}"#);
        let mut liveness = |pid: u32, start: Option<&str>| {
            assert_eq!(pid, 42);
            assert_eq!(start, Some("440836208"));
            ProcessLiveness::Live
        };
        assert_eq!(
            liveness_from(&recorded, &mut liveness, true),
            RuntimeControlLiveness::Up
        );
    }

    #[test]
    fn a_dead_or_recycled_pid_is_down() {
        let recorded = pointer(r#"{"pid": 42, "procStart": "440836208"}"#);
        let mut liveness = |_: u32, _: Option<&str>| ProcessLiveness::Dead;
        assert_eq!(
            liveness_from(&recorded, &mut liveness, true),
            RuntimeControlLiveness::Down
        );
    }

    #[test]
    fn a_pointer_without_a_pid_is_down() {
        let recorded = pointer(r#"{"procStart": "440836208"}"#);
        let mut liveness = |_: u32, _: Option<&str>| panic!("must not probe without a pid");
        assert_eq!(
            liveness_from(&recorded, &mut liveness, true),
            RuntimeControlLiveness::Down
        );
    }

    #[test]
    fn a_pointer_without_a_start_token_still_probes_the_pid() {
        let recorded = pointer(r#"{"pid": 42}"#);
        let mut liveness = |_: u32, start: Option<&str>| {
            assert_eq!(start, None);
            ProcessLiveness::Live
        };
        assert_eq!(
            liveness_from(&recorded, &mut liveness, true),
            RuntimeControlLiveness::Up
        );
    }

    #[test]
    fn extra_pointer_fields_are_ignored() {
        let recorded = pointer(
            r#"{"pid": 42, "procStart": "1", "sessionId": "s", "environmentId": "e", "source": "standalone"}"#,
        );
        let mut liveness = |_: u32, _: Option<&str>| ProcessLiveness::Live;
        assert_eq!(
            liveness_from(&recorded, &mut liveness, true),
            RuntimeControlLiveness::Up
        );
    }

    #[test]
    fn a_project_root_with_no_pointer_is_unknown() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            probe_with(
                dir.path(),
                &std::collections::BTreeMap::new(),
                |_: u32, _: Option<&str>| ProcessLiveness::Live,
                true,
            ),
            RuntimeControlLiveness::Unknown,
            "an unseen project root has no pointer to read",
        );
    }

    #[test]
    fn an_empty_named_home_never_reads_the_native_pointer() {
        let temp = tempfile::tempdir().unwrap();
        let named_home = temp.path().join("named");
        std::fs::create_dir(&named_home).unwrap();
        let home_env = std::collections::BTreeMap::from([(
            "HOME".to_owned(),
            temp.path().to_string_lossy().into_owned(),
        )]);
        let named_env = crate::agents::ProviderLogin::named(
            crate::ids::AgentKind::new_unchecked("claude"),
            "work".parse().unwrap(),
            named_home,
        )
        .unwrap()
        .env(&home_env);
        let project = temp.path().join(".claude/projects/-workspace-project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join(POINTER_FILE), r#"{"pid":42,"procStart":"1"}"#).unwrap();
        let liveness = |pid, start: Option<&str>| {
            if pid == 42 && start == Some("1") {
                ProcessLiveness::Live
            } else {
                ProcessLiveness::Dead
            }
        };
        let workspace = Path::new("/workspace/project");
        assert_eq!(
            probe_with(workspace, &home_env, liveness, true),
            RuntimeControlLiveness::Up
        );
        assert_eq!(
            probe_with(workspace, &named_env, liveness, true),
            RuntimeControlLiveness::Unknown
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn dead_pid_reports_unknown_for_foreign_namespace_room_and_down_when_roomless() {
        let recorded = pointer(r#"{"pid": 42, "procStart": "440836208"}"#);
        let mut liveness = |_: u32, _: Option<&str>| ProcessLiveness::Dead;
        assert_eq!(
            liveness_from(&recorded, &mut liveness, false),
            RuntimeControlLiveness::Unknown,
            "foreign-namespace observer must not veto host serving on bare procStart"
        );
        assert_eq!(
            liveness_from(&recorded, &mut liveness, true),
            RuntimeControlLiveness::Down,
            "host or roomless observer reports Down"
        );
    }

    #[test]
    fn pointer_paths_follow_override_then_flattened_bucket_order() {
        let config = PathBuf::from("/config");
        let paths = pointer_paths_under(&[config], Path::new("/repo/main"), |_| {
            vec!["short-name".to_owned(), "-repo-main".to_owned()]
        });
        assert_eq!(
            paths,
            [
                PathBuf::from("/config/projects/short-name/bridge-pointer.json"),
                PathBuf::from("/config/projects/-repo-main/bridge-pointer.json"),
            ]
        );
    }
}
