//! The room a call acts on, opened as a participant for that call alone.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::mcp::Failure;
use crate::store::snapshot::SidebarSnapshot;
use crate::workspace::WorkspaceResolver;
use crate::{ResolvedWorkspace, RuntimePaths, StatePaths, Store};

/// The room `dir` takes part in, with its existing store.
pub(super) struct Room {
    pub(super) workspace: ResolvedWorkspace,
    pub(super) store: Store,
}

impl Room {
    /// Open the room `dir` takes part in; a room with no readable workspace
    /// record is no room, and nothing here creates one.
    pub(super) fn open(dir: &Path) -> Result<Self, Failure> {
        let workspace = WorkspaceResolver::resolve_participant(dir, None)
            .context("resolving current workspace")?;
        let paths = StatePaths::for_project_root(&workspace.project_root)
            .context("preparing store paths")?;
        let no_room = || {
            Failure::new(format!(
                "no room at {}: run `rimz start` there",
                workspace.project_root.display()
            ))
        };
        if crate::workspace::record::read(&paths.workspace_record).is_err() {
            return Err(no_room());
        }
        let runtime = RuntimePaths::for_state(&paths).context("preparing runtime paths")?;
        let store = Store::open_existing(paths, runtime).ok_or_else(no_room)?;
        Ok(Self { workspace, store })
    }

    /// Open the room `state` already names while keeping `checkout` as `worktree_root`, so a
    /// workflow run whose checkout lies in another repository still books in its own room.
    pub(super) fn open_state(state: &StatePaths, checkout: PathBuf) -> Result<Self, Failure> {
        let no_room = || {
            Failure::new(format!(
                "no room for workspace {}: run `rimz start` there",
                state.workspace_id
            ))
        };
        let record =
            crate::workspace::record::read(&state.workspace_record).map_err(|_| no_room())?;
        let runtime = RuntimePaths::for_state(state).context("preparing runtime paths")?;
        let store = Store::open_existing(state.clone(), runtime).ok_or_else(no_room)?;
        let workspace = ResolvedWorkspace {
            workspace_id: state.workspace_id.clone(),
            project_root: record.project_root,
            cwd_project_root: None,
            root_class: record.root_class,
            worktree_root: checkout,
            worktree_branch: None,
            session_name: record.session_name,
            mux_hint: None,
        };
        Ok(Self { workspace, store })
    }

    /// One private pane read folded over the rollup, as a command resolves agents against.
    pub(super) fn resolution_snapshot(&self) -> anyhow::Result<SidebarSnapshot> {
        Ok(crate::sidebar::produce::resolution_snapshot(
            &self.workspace,
            &self.store,
            None,
        )?)
    }

    pub(super) fn resolution_snapshot_with_context(&self) -> anyhow::Result<SidebarSnapshot> {
        Ok(self
            .resolution_snapshot()?
            .with_agent_context(crate::store::agent_context::read_all(
                self.store.runtime_paths(),
            )))
    }

    /// The cached rollup with the daemon-mode reap applied, the roster a stop or join of the
    /// command of the same job reads.
    pub(super) fn alive_snapshot(&self) -> anyhow::Result<SidebarSnapshot> {
        let base = self
            .store
            .snapshot_cached()
            .context("reading agent snapshot")?;
        Ok(crate::sidebar::consumer::cached_alive_snapshot(
            base,
            self.store.runtime_paths(),
            &self.workspace.session_name,
        ))
    }

    /// The room a stop acts in, on the backend the room's own pin names.
    pub(super) fn stop_room(&self) -> crate::launcher::stop::StopRoom<'_> {
        crate::launcher::stop::StopRoom {
            workspace: &self.workspace,
            store: &self.store,
            mux: None,
        }
    }

    /// The room snapshot the sidebar host published.
    pub(super) fn published_snapshot(&self) -> anyhow::Result<SidebarSnapshot> {
        crate::sidebar::consumer::PublishedSnapshotReader::new(
            self.store.runtime_paths().clone(),
            self.workspace.session_name.clone(),
            None,
        )
        .read(self.store.paths())
        .context("reading the room snapshot")
    }
}
