//! The shared entry for participant-facing commands: resolve the current workspace, open its
//! existing store, and derive the current channel in one step. An absent or unreadable workspace
//! record refuses; participation never creates room state or re-records its identity.
//!
//! Commands that address a running room open a `Ctx` and read what they need from it. Commands that
//! name or create a room by path (`start`, `attach`, `setup`) resolve directly through
//! `WorkspaceResolver::resolve` instead.
//!
//! `gc`, `accounts use`, and `message sweep` without `--workspace-id` address the running room
//! through `resolve_participant` directly, then use `open_existing_store` so they never create a
//! store or re-record it before a refusal.

use anyhow::{Context, Result};

use rimz::ids::{MuxName, WorkspaceId};
use rimz::store::snapshot::SidebarSnapshot;
use rimz::workspace::WorkspaceResolver;
use rimz::workspace::record;
use rimz::{ResolvedWorkspace, RuntimePaths, StatePaths, Store};

use super::GlobalFlags;

/// The current room, opened as a participant.
pub(crate) struct Ctx {
    pub(crate) workspace: ResolvedWorkspace,
    pub(crate) store: Store,
    channel: std::sync::OnceLock<super::CurrentChannel>,
    mux: Option<MuxName>,
}

impl Ctx {
    /// Open the room the current directory participates in.
    pub(crate) fn open(globals: &GlobalFlags) -> Result<Self> {
        let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())
            .context("resolving current workspace")?;
        let store = super::require_existing_store(&workspace)?;
        let channel = std::sync::OnceLock::new();
        let mux = globals.mux;
        Ok(Self {
            workspace,
            store,
            channel,
            mux,
        })
    }

    /// The room a launch already entered, anchored at its caller's checkout.
    pub(crate) fn entered(
        workspace: ResolvedWorkspace,
        store: Store,
        mux: Option<MuxName>,
    ) -> Self {
        Self {
            workspace,
            store,
            channel: std::sync::OnceLock::new(),
            mux,
        }
    }

    /// Open a workspace named by a detached helper without recording it again.
    pub(crate) fn for_workspace(
        workspace_id: WorkspaceId,
        mux_hint: Option<MuxName>,
    ) -> Result<Self> {
        let paths =
            StatePaths::for_workspace(workspace_id.clone()).context("preparing store paths")?;
        let record = record::read(&paths.workspace_record)
            .with_context(|| super::no_room(format_args!("for workspace {workspace_id}")))?;
        let workspace = ResolvedWorkspace {
            workspace_id,
            project_root: record.project_root.clone(),
            cwd_project_root: None,
            root_class: record.root_class,
            worktree_root: record.project_root,
            worktree_branch: None,
            session_name: record.session_name,
            mux_hint,
        };
        let store = super::open_existing_store_at(paths)?.with_context(|| {
            super::no_room(format_args!("for workspace {}", workspace.workspace_id))
        })?;
        let channel = std::sync::OnceLock::new();
        Ok(Self {
            workspace,
            store,
            channel,
            mux: mux_hint,
        })
    }

    /// The channel this command runs in, when it is scoped to a named lane.
    pub(crate) fn channel(&self) -> Option<&rimz::ids::LaneName> {
        self.current_channel().as_deref()
    }

    pub(super) fn current_channel(&self) -> &super::CurrentChannel {
        self.channel
            .get_or_init(|| super::current_channel(&self.workspace, Some(&self.store)))
    }

    pub(crate) fn address_context(&self) -> rimz::address::AddressContext {
        self.current_channel().address_context()
    }

    /// The backend the command was pinned to with `--mux`, if any.
    pub(crate) fn mux(&self) -> Option<MuxName> {
        self.mux
    }

    /// The runtime paths for this workspace, as the open store already resolved them.
    pub(crate) fn runtime(&self) -> &RuntimePaths {
        self.store.runtime_paths()
    }

    /// The cached agent rollup.
    pub(crate) fn cached_snapshot(&self) -> Result<SidebarSnapshot> {
        self.store
            .snapshot_cached()
            .context("reading agent snapshot")
    }

    /// The agent roster the sidebar shows: the cached rollup with the daemon-mode
    /// reap applied, so paneless Codex ghosts the app-server no longer holds drop
    /// exactly as `rimz agents list` and the sidebar drop them. Best-effort and
    /// fail-safe — an absent daemon-reap cache keeps every session
    /// (see `SidebarSnapshot::reap_runtime`).
    pub(crate) fn alive_snapshot(&self) -> Result<SidebarSnapshot> {
        super::alive_snapshot(&self.store, &self.workspace.session_name)
    }

    /// Fold the store rollup over the host's published pane frame and agent projection, then run
    /// the consumer enrich spine: context sidecars, the machine-config fold over the published
    /// account cache (which stamps each agent's sign-in), and the cache clocks. Forks no mux,
    /// git, or provider probe and writes no publication.
    pub(crate) fn published_snapshot(&self) -> Result<SidebarSnapshot> {
        rimz::sidebar::consumer::PublishedSnapshotReader::new(
            self.runtime().clone(),
            self.workspace.session_name.clone(),
            None,
        )
        .read(self.store.paths())
        .context("reading the room snapshot")
    }

    /// Resolve against one private fresh pane read folded over the rollup, without group-root,
    /// spending, account, dashboard, or git enrichment. Just-started sessionless panes are
    /// addressable; unavailable muxes fall back to the rollup. No host-owned pane, projection, or
    /// metrics publication is written.
    pub(crate) fn resolution_snapshot(&self) -> Result<SidebarSnapshot> {
        Ok(rimz::sidebar::produce::resolution_snapshot(
            &self.workspace,
            &self.store,
            self.mux,
        )?)
    }

    pub(crate) fn fold_agent_context(&self, snapshot: SidebarSnapshot) -> SidebarSnapshot {
        snapshot.with_agent_context(rimz::store::agent_context::read_all(self.runtime()))
    }

    pub(crate) fn resolution_snapshot_with_context(&self) -> Result<SidebarSnapshot> {
        self.resolution_snapshot()
            .map(|snapshot| self.fold_agent_context(snapshot))
    }
}
