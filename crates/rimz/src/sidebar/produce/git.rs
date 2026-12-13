//! Producer-side git root enumeration for worktree grouping.
//!
//! Per-worktree diff/branch/landed facts live in `sidebar::refresh::git_stats`;
//! this module keeps the fetch-tick root probe that lets a repo room group
//! linked worktrees before any row resolves inside them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::disk::atomic;
use crate::sidebar::refresh::git_stats::{WorktreeRootsCache, read_group_roots_cache};
use crate::utils::time::unix_now_ms;
use crate::workspace::RootClass;

/// The room's enumerated group roots, so a repo checkout parked outside the
/// project root still groups as project-related instead of folding into
/// `external`. Cached under
/// `WORKTREE_ROOTS_TTL`: the set changes only on `git worktree add/remove` or
/// on room re-record, so re-probing every tick would be pure overhead. The
/// group-roots lane is shared across root classes, and that is sound:
/// the persisted class flips only with a workspace re-record — a session
/// boundary, whose freshness floor refuses the cached set — so a stale
/// other-class enumeration never outlives the produce that learns the new
/// class. Empty on a directory/marker-less scratch room or a probe failure,
/// which leaves the reducer's row-derived git roots and `project_root` prefix
/// test to stand alone.
pub(in crate::sidebar::produce) fn project_group_roots(
    project_root: &Path,
    root_class: RootClass,
    runtime: &crate::RuntimePaths,
    min_refreshed_at_ms: Option<u64>,
) -> (Vec<PathBuf>, BTreeMap<PathBuf, String>) {
    let cache_path = runtime.group_roots_path();
    let cache = read_group_roots_cache(&cache_path);
    let now_ms = unix_now_ms();
    // The freshness floor is `ProduceOptions::min_roots_cache_ms` on the host,
    // which a session boundary sets and a focus move leaves unset, and the
    // pane floor on a one-shot read. An enumeration older than that instant is
    // refused even inside the TTL — a brand-new checkout groups correctly on
    // its first agent's first snapshot.
    let floor_ok =
        |w: &&WorktreeRootsCache| min_refreshed_at_ms.is_none_or(|min| w.refreshed_at_ms >= min);
    if let Some(cached) = cache
        .as_ref()
        .as_ref()
        .filter(|w| w.is_fresh(now_ms))
        .filter(floor_ok)
    {
        return (cached.roots.clone(), cached.marker_names.clone());
    }
    let roots = list_group_roots(project_root, root_class);
    let marker_names = roots
        .iter()
        .filter_map(|root| {
            crate::worktree::read_marker_from_checkout_metadata(root)
                .ok()
                .flatten()
                .map(|marker| (root.clone(), marker.name))
        })
        .collect::<BTreeMap<_, _>>();
    let cache = WorktreeRootsCache {
        refreshed_at_ms: now_ms,
        roots,
        marker_names,
    };
    if let Err(err) = atomic::write_temp_then_rename_cache(&cache_path, &cache) {
        tracing::warn!(path = %cache_path.display(), error = %err, "sidebar worktree-roots cache write failed");
    }
    (cache.roots, cache.marker_names)
}

/// Enumerate group roots by the room root's class: a repo room reports its
/// worktree checkouts. Directory and non-git marker rooms enumerate no children;
/// git-backed agents contribute their own resolved worktree roots during the
/// row fold.
fn list_group_roots(project_root: &Path, root_class: RootClass) -> Vec<PathBuf> {
    match root_class {
        RootClass::Repo => list_worktree_roots(project_root),
        RootClass::Directory => Vec::new(),
        RootClass::Marker => {
            if project_root.join(".git").exists() {
                list_worktree_roots(project_root)
            } else {
                Vec::new()
            }
        }
    }
}

/// The absolute checkout root of every worktree, main and linked alike, as
/// `git worktree list` reports them. Linked worktrees report absolute paths,
/// so a checkout outside the project root is captured here exactly as the
/// reducer needs it; a failed listing reads as none.
fn list_worktree_roots(project_root: &Path) -> Vec<PathBuf> {
    crate::worktree::worktree_paths(project_root).unwrap_or_default()
}

#[cfg(test)]
mod tests;
