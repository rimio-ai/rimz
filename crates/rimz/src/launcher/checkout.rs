//! Checkout admission, settlement, and caller-path translation.

use super::{Interaction, Notice};
use crate::agents::AgentState;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

pub fn unmanaged_checkout_prompt(name: &str, path: &Path) -> String {
    format!(
        "Worktree `{name}` at {} is not RimZ-managed. Enter it without adopting it or enabling automatic cleanup?",
        path.display()
    )
}

pub fn cross_repo_prompt(room_root: &Path, git_root: &Path) -> (String, &'static str) {
    let details = format!(
        "  room root: {}\n  current git root: {}\n  \
         the worktree will be created under the current Git root's configured worktree directory\n  \
         this room will not list, remove, or garbage-collect that cross-repo worktree",
        room_root.display(),
        git_root.display(),
    );
    (
        details,
        "Create the worktree at the current Git root and manage its cleanup from there?",
    )
}

pub fn resolve_launch_checkout(
    workspace: &crate::ResolvedWorkspace,
    config: &crate::config::MachineConfig,
    worktree: Option<&str>,
    cwd: Option<&std::path::Path>,
    base: crate::worktree::LaunchBase,
    interaction: &mut dyn Interaction,
) -> Result<Option<crate::worktree::LaunchCheckout>> {
    if worktree.is_some() {
        config.require_readable_core("create a worktree")?;
    }
    let config = &config.agents.worktree;
    let launch =
        match crate::worktree::resolve_launch_checkout(workspace, config, worktree, cwd, base) {
            Ok(launch) => launch,
            Err(crate::worktree::WorktreeErr::Unmarked { name, .. }) => {
                let launch =
                    crate::worktree::resolve_unmanaged_launch_checkout(workspace, config, &name)?;
                if !interaction.unmanaged_checkout(&name, &launch.cwd)? {
                    interaction.notice(Notice::Warning("Launch aborted; nothing changed."))?;
                    return Ok(None);
                }
                launch
            }
            Err(err) => return Err(err.into()),
        };
    if let Some(marker) = &launch.created {
        record_creation(workspace, marker);
    }
    if let Some(stale) = &launch.stale_base {
        interaction.notice(Notice::Warning(&format!(
            "warning: {stale}; fast-forward {} first, or set agents.worktree.base to fresh",
            stale.branch,
        )))?;
    }
    if let Some(failure) = &launch.trunk_fetch {
        interaction.notice(Notice::Warning(&format!("warning: {failure}")))?;
    }
    Ok(Some(launch))
}

fn record_creation(workspace: &crate::ResolvedWorkspace, marker: &crate::worktree::WorktreeMarker) {
    match open_launch_store(workspace) {
        Ok(store) => crate::worktree::emit_worktree_created(&store, workspace, marker),
        Err(error) => tracing::debug!(%error, "skipping worktree signal: store unavailable"),
    }
}

pub(super) fn open_launch_store(workspace: &crate::ResolvedWorkspace) -> Result<crate::Store> {
    let paths = crate::StatePaths::for_project_root(&workspace.project_root)
        .context("preparing store paths")?;
    let runtime = crate::RuntimePaths::for_state(&paths).context("preparing runtime paths")?;
    let store = crate::Store::open(paths, runtime).context("opening store")?;
    store
        .record_workspace(workspace)
        .context("recording workspace metadata")?;
    Ok(store)
}

pub fn confirm_cross_repo_worktree(
    workspace: &crate::ResolvedWorkspace,
    interaction: &mut dyn Interaction,
) -> Result<bool> {
    if workspace
        .cwd_project_root
        .as_deref()
        .is_none_or(|root| root == workspace.project_root)
    {
        return Ok(true);
    }
    interaction.cross_repo(workspace)
}

pub fn pinned_room_root() -> Option<PathBuf> {
    crate::utils::env::var(crate::workspace::ENV_WORKSPACE_ID)
        .ok()
        .zip(crate::utils::env::var_os(
            crate::workspace::ENV_PROJECT_ROOT,
        ))
        .and_then(|(id, root)| crate::workspace::verify_pin(&id, &PathBuf::from(root)))
}

pub fn check_launch_room(root: Option<&Path>) -> Result<()> {
    let Some(root) = root else {
        return Ok(());
    };
    let Some(caller) = crate::harness::ancestry::CallerIdentity::from_env() else {
        return Ok(());
    };
    let pinned = crate::utils::env::var(crate::workspace::ENV_WORKSPACE_ID)
        .ok()
        .zip(crate::utils::env::var_os(
            crate::workspace::ENV_PROJECT_ROOT,
        ))
        .and_then(|(id, root)| crate::workspace::verify_pin(&id, std::path::Path::new(&root)));
    let Some(pinned) = pinned else {
        return Ok(());
    };
    let workspace = crate::WorkspaceResolver::resolve_participant(".", Some(root.to_path_buf()))?;
    let pinned =
        crate::StatePaths::for_workspace(crate::ids::WorkspaceId::from_project_root(&pinned))?;
    let target = crate::StatePaths::for_project_root(&workspace.project_root)?;
    crate::harness::ancestry::check_launch_room(
        Some(&caller),
        Some((&pinned.workspace_id, &pinned.dir_name)),
        (&target.workspace_id, &target.dir_name),
        root,
    )?;
    Ok(())
}

pub fn anchor_caller_workspace(
    workspace: crate::ResolvedWorkspace,
    caller: Option<&crate::agents::AgentState>,
    root: Option<&Path>,
) -> Result<crate::ResolvedWorkspace> {
    let Some(path) = caller.and_then(AgentState::lane_path) else {
        tracing::debug!("caller has no recorded checkout; keeping invoking cwd");
        return Ok(workspace);
    };
    if !Path::new(path).is_dir() {
        anyhow::bail!(
            "the calling agent's checkout `{path}` no longer exists; restart that agent from an existing checkout before it launches another"
        );
    }
    let mut anchored =
        crate::workspace::WorkspaceResolver::resolve_participant(path, root.map(Path::to_path_buf))
            .with_context(|| format!("resolving the calling agent's checkout `{path}`"))?;
    anchored.worktree_root = Path::new(path)
        .canonicalize()
        .with_context(|| format!("resolving the calling agent's launch directory `{path}`"))?;
    Ok(anchored)
}

pub fn resolve_launch_cwd(path: Option<&std::path::Path>) -> Result<Option<std::path::PathBuf>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let mapped = crate::sandbox::map_caller_path(path);
    let host = if mapped.is_absolute() {
        mapped
    } else {
        crate::utils::env::current_dir()
            .context("reading the caller cwd")?
            .join(mapped)
    };
    if !host.is_dir() {
        anyhow::bail!(
            "--cwd `{}` is not a directory; create it first or pass an existing one",
            path.display()
        );
    }
    host.canonicalize()
        .map(Some)
        .with_context(|| format!("resolving --cwd `{}`", path.display()))
}

/// Stamp a tree this launch created with the loop fire the launch was made under, so the
/// fire's task finds it; a reused tree, or a launch under no fire, is left alone.
pub(super) fn stamp_created_tree(
    launch: &crate::worktree::LaunchCheckout,
    fire: Option<&crate::ids::FireId>,
) {
    let (Some(fire), Some(_)) = (fire, &launch.created) else {
        return;
    };
    if let Err(error) = crate::worktree::stamp_loop_fire(&launch.cwd, fire) {
        tracing::warn!(%fire, %error, path = %launch.cwd.display(), "the launch's tree carries no fire stamp");
    }
}

/// Remove a tree this launch created under a generated name when the launch is refused after
/// making it, so a refusal that repeats leaves no checkouts behind. A named tree stays for the
/// user to trust and the next recheck to reuse, and a reused tree is left alone.
pub(super) fn discard_created_tree(
    launch: &crate::worktree::LaunchCheckout,
    hooks: &crate::config::WorktreeHooks,
) {
    let Some(marker) = launch
        .created
        .as_ref()
        .filter(|_| launch.generated_name().is_some())
    else {
        return;
    };
    let memo = crate::worktree::LandedMemo::load(&marker.repo_root);
    let removed = crate::worktree::remove_marked_worktree(
        &marker.repo_root,
        &marker.worktree_path,
        marker,
        true,
        hooks,
        &memo,
    );
    memo.save();
    if let Err(error) = removed {
        tracing::warn!(%error, path = %marker.worktree_path.display(), "the refused launch's tree was not removed");
    }
}
