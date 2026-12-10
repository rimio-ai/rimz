use std::path::{Path, PathBuf};

use crate::workspace;

/// Nearest ancestor whose `comm` matches `source` within the hook's own RimZ
/// state world. A hook without `RIMZ_AGENT_PID` (for example, `xtask sandbox
/// in` run from a host agent pane) must not adopt an ancestor from another
/// state world, so [`crate::mux::domain::ProcessDomain::same_world_as_process`]
/// rejects foreign domains and fails closed when env is unreadable.
pub(super) fn walk_to_agent_ancestor(source: &str) -> Option<u32> {
    let domain = crate::mux::domain::ProcessDomain::current();
    walk_to_agent_ancestor_in(
        crate::proc::ancestor_pids(),
        crate::proc::comm,
        |pid| domain.same_world_as_process(pid),
        source,
    )
}

fn walk_to_agent_ancestor_in(
    ancestors: impl IntoIterator<Item = u32>,
    mut comm: impl FnMut(u32) -> Option<String>,
    mut same_world: impl FnMut(u32) -> bool,
    source: &str,
) -> Option<u32> {
    ancestors.into_iter().find(|pid| {
        comm(*pid).is_some_and(|name| matches_agent_kind(&name, source)) && same_world(*pid)
    })
}

/// Whether `pid` can belong to `target`: false when `pid` carries a
/// verified room pin for another workspace, true when it matches or carries no
/// verified pin (so standalone same-domain agents without a room pin still link).
pub fn ancestor_matches_workspace(pid: u32, target: &crate::WorkspaceId) -> bool {
    ancestor_matches_workspace_with(|key| crate::proc::env_var(pid, key), target)
}

fn ancestor_matches_workspace_with(
    env_var: impl Fn(&str) -> Option<String>,
    target: &crate::WorkspaceId,
) -> bool {
    let Some(id) = env_var(workspace::ENV_WORKSPACE_ID) else {
        return true;
    };
    let Some(root) = env_var(workspace::ENV_PROJECT_ROOT) else {
        return true;
    };
    workspace::verify_pin(&id, Path::new(&root)).is_none_or(|verified_root| {
        crate::WorkspaceId::from_project_root(&verified_root) == *target
    })
}

/// Whether the kernel-reported `comm` is one of the agent's declared process
/// names — its own binary plus any launcher (Codex ships as a JS bundle, so
/// its `comm` is `node`) or a target-triple release-binary name. The set lives
/// on the definition; an unregistered kind falls back to the exact-name match.
pub(super) fn matches_agent_kind(comm: &str, source: &str) -> bool {
    match crate::agents::spec_by_kind(source) {
        Some(definition) => definition.runs_as(comm),
        None => comm == source,
    }
}

/// Verified pin roots from live processes of this agent kind at the hook's
/// cwd in the hook's RimZ state world — the recovery source for a
/// daemon-routed hook (`run_feed`). The agent spawned its hook with the
/// session cwd, so the in-pane agent process sharing that cwd carries the
/// pane's pin. Every declared process name is a candidate — launchers
/// included (`node` for Codex's JS bundle), so an unrelated same-name
/// process at the same cwd can enter the scan;
/// [`crate::mux::domain::ProcessDomain::same_world_as_process`] skips
/// processes in foreign state worlds (or with unreadable env), and the
/// per-candidate [`workspace::verify_pin`] and the resolver's all-agree rule
/// keep a stray candidate degrading to the static ladder rather than
/// misrouting. Predicates run cheap-first (`comm`, then the `cwd` readlink,
/// then the `environ` reads) so only this agent's processes pay the
/// process-private reads; unsupported hosts yield nothing and the resolver
/// falls back to the static ladder.
pub fn sibling_agent_pins(source: &str, cwd: &Path) -> Vec<PathBuf> {
    let domain = crate::mux::domain::ProcessDomain::current();
    crate::proc::list_processes()
        .into_iter()
        .filter(|info| {
            crate::proc::comm(info.pid).is_some_and(|comm| matches_agent_kind(&comm, source))
        })
        .filter(|info| crate::proc::cwd(info.pid).is_some_and(|proc_cwd| proc_cwd == cwd))
        .filter(|info| domain.same_world_as_process(info.pid))
        .filter_map(|info| {
            let id = crate::proc::env_var(info.pid, workspace::ENV_WORKSPACE_ID)?;
            let root = crate::proc::env_var(info.pid, workspace::ENV_PROJECT_ROOT)?;
            workspace::verify_pin(&id, Path::new(&root))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_to_agent_ancestor_skips_foreign_domain_matches() {
        let found = walk_to_agent_ancestor_in(
            [10, 20, 30],
            |pid| match pid {
                10 => Some("bash".to_owned()),
                20 | 30 => Some("claude".to_owned()),
                _ => None,
            },
            |pid| pid == 30,
            "claude",
        );
        assert_eq!(found, Some(30));

        let none = walk_to_agent_ancestor_in(
            [10, 20],
            |pid| match pid {
                10 => Some("bash".to_owned()),
                20 => Some("claude".to_owned()),
                _ => None,
            },
            |_| false,
            "claude",
        );
        assert_eq!(none, None);
    }

    #[test]
    fn ancestor_matches_workspace_rejects_only_verified_other_room_pin() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let root_a = dir_a.path().canonicalize().unwrap();
        let root_b = dir_b.path().canonicalize().unwrap();
        let id_a = crate::WorkspaceId::from_project_root(&root_a);
        let id_b = crate::WorkspaceId::from_project_root(&root_b);

        assert!(ancestor_matches_workspace_with(|_| None, &id_b));
        assert!(ancestor_matches_workspace_with(
            |key| (key == workspace::ENV_WORKSPACE_ID).then(|| id_a.to_string()),
            &id_b,
        ));
        let same_room = [
            (workspace::ENV_WORKSPACE_ID, id_b.to_string()),
            (workspace::ENV_PROJECT_ROOT, root_b.display().to_string()),
        ];
        assert!(ancestor_matches_workspace_with(
            |key| same_room
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone()),
            &id_b,
        ));
        let other_room = [
            (workspace::ENV_WORKSPACE_ID, id_a.to_string()),
            (workspace::ENV_PROJECT_ROOT, root_a.display().to_string()),
        ];
        assert!(!ancestor_matches_workspace_with(
            |key| other_room
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone()),
            &id_b,
        ));
    }
}
