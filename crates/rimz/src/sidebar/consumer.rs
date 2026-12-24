//! Passive snapshot reads: fresh store rollup over host-published panes and projection.
//!
//! The host's retained-input fold shares the enrichment core, not publication reads. Neither fold
//! probes mux, git, or providers or writes durable store truth.

use std::sync::Arc;

use crate::config::MachineConfig;
use crate::ids::PaneId;
use crate::store::snapshot::SidebarSnapshot;
use crate::{RuntimePaths, StatePaths, Store};

use super::cache::read_snapshot_cache;
use super::enrich::{FoldOpts, WorkspaceSnapshot, enrich_workspace, project_local};

#[cfg(test)]
mod tests;

/// Re-exported for long-lived consumers (the sidebar fetch worker), which sit
/// behind this module's read-only boundary and never import `crate::store`.
pub use crate::store::snapshot::RollupCursor;

/// Published-cache reader and incremental store-rollup state.
pub struct PublishedSnapshotReader {
    runtime: RuntimePaths,
    session: String,
    exclude: Option<PaneId>,
    cursor: RollupCursor,
}

impl PublishedSnapshotReader {
    pub fn new(runtime: RuntimePaths, session: impl Into<String>, exclude: Option<PaneId>) -> Self {
        Self {
            runtime,
            session: session.into(),
            exclude,
            cursor: RollupCursor::new(),
        }
    }

    pub fn read(&mut self, state: &StatePaths) -> crate::store::snapshot::Result<SidebarSnapshot> {
        read_published_snapshot(
            &mut self.cursor,
            state,
            &self.runtime,
            &self.session,
            self.exclude.as_ref(),
        )
    }

    /// Read the published snapshot using a caller-supplied [`MachineConfig`], skipping the
    /// default full lenient load inside enrichment.
    pub fn read_with_config(
        &mut self,
        state: &StatePaths,
        config: Arc<MachineConfig>,
    ) -> crate::store::snapshot::Result<SidebarSnapshot> {
        read_published_snapshot_with_config(
            &mut self.cursor,
            state,
            &self.runtime,
            &self.session,
            self.exclude.as_ref(),
            Some(config),
        )
    }
}

/// Read the event-fresh store rollup through a warm incremental cursor.
/// A one-shot caller passes a fresh cursor; failures preserve the unreadable cause.
pub fn rollup_snapshot(
    state: &StatePaths,
    cursor: &mut RollupCursor,
) -> crate::store::snapshot::Result<SidebarSnapshot> {
    match crate::store::snapshot::read_fresh_latest(state) {
        Some(snapshot) => Ok(snapshot),
        None => Ok(crate::store::snapshot::assemble(
            state,
            &cursor.fold(state)?,
            crate::store::RuntimeScope::Runtime,
        )),
    }
}

/// Fold the event-fresh rollup over published panes and sidecars without external probes.
pub(super) fn read_published_snapshot(
    cursor: &mut RollupCursor,
    state: &StatePaths,
    runtime: &RuntimePaths,
    session: &str,
    exclude: Option<&PaneId>,
) -> crate::store::snapshot::Result<SidebarSnapshot> {
    read_published_snapshot_with_config(cursor, state, runtime, session, exclude, None)
}

fn read_published_snapshot_with_config(
    cursor: &mut RollupCursor,
    state: &StatePaths,
    runtime: &RuntimePaths,
    session: &str,
    exclude: Option<&PaneId>,
    config: Option<Arc<MachineConfig>>,
) -> crate::store::snapshot::Result<SidebarSnapshot> {
    let (workspace, frame) =
        read_published_workspace_snapshot(cursor, state, runtime, session, config)?;
    Ok(project_local(workspace, frame.as_deref(), exclude))
}

/// Whether the producer has published a pane frame for `session`.
///
/// The one-shot frame command uses this gate to prefer the passive consumer
/// path without mistaking a valid frameless rollup for a published frame.
pub fn published_frame_exists(runtime: &RuntimePaths, session: &str) -> bool {
    read_snapshot_cache(&runtime.pane_frame_path(), session).is_some()
}

fn read_published_workspace_snapshot(
    cursor: &mut RollupCursor,
    state: &StatePaths,
    runtime: &RuntimePaths,
    session: &str,
    config: Option<Arc<MachineConfig>>,
) -> crate::store::snapshot::Result<(
    WorkspaceSnapshot,
    Option<std::sync::Arc<super::frame::PaneFrame>>,
)> {
    let base = rollup_snapshot(state, cursor)?;
    let cache = read_snapshot_cache(&runtime.pane_frame_path(), session);
    let agent_projection = super::agent_projection::read_publication(runtime, session).map_or_else(
        super::agent_projection::AgentProjection::default,
        |published| {
            super::agent_projection::project_published_for_frame(
                &published,
                &base,
                cache.as_deref(),
            )
        },
    );
    let workspace = fold_workspace(
        base,
        cache.as_deref(),
        agent_projection,
        state,
        runtime,
        config,
    );
    Ok((workspace, cache))
}

pub(crate) fn fold_workspace(
    base: SidebarSnapshot,
    frame: Option<&super::frame::PaneFrame>,
    agent_projection: super::agent_projection::AgentProjection,
    state: &StatePaths,
    runtime: &RuntimePaths,
    config: Option<Arc<MachineConfig>>,
) -> WorkspaceSnapshot {
    let store = Store::open_existing(state.clone(), runtime.clone());
    enrich_workspace(
        base,
        frame,
        state,
        runtime,
        store.as_ref(),
        FoldOpts {
            producing: false,
            fresh_roots: None,
            config,
            lanes: None,
            agent_projection,
        },
        &crate::diag::DiagSink::disabled(),
    )
}

/// Apply cheap producer-published liveness to a cached store rollup.
pub fn cached_alive_snapshot(
    mut base: SidebarSnapshot,
    runtime: &RuntimePaths,
    session: &str,
) -> SidebarSnapshot {
    let frame_panes =
        read_snapshot_cache(&runtime.pane_frame_path(), session).map(|frame| frame.to_pane_refs());
    reap_cached_daemon_sessions_with(&mut base, runtime, frame_panes.as_deref());
    crate::store::agent_context::attach_rest_certificates(
        runtime,
        std::sync::Arc::make_mut(&mut base.agents),
    );
    if let Some(frame_panes) = frame_panes {
        let (panes, projection) =
            read_published_agent_projection(&base, frame_panes, runtime, session);
        super::enrich::fill_own_lanes(&mut base, &panes, &projection.local_sessions);
        base = base.with_local_sessions(&panes, projection.local_sessions);
    }
    base
}

/// Apply cached daemon-session reap without local-session enrichment.
pub fn reap_cached_daemon_sessions(
    mut snapshot: SidebarSnapshot,
    runtime: &RuntimePaths,
    session: &str,
) -> SidebarSnapshot {
    let frame_panes =
        read_snapshot_cache(&runtime.pane_frame_path(), session).map(|frame| frame.to_pane_refs());
    reap_cached_daemon_sessions_with(&mut snapshot, runtime, frame_panes.as_deref());
    snapshot
}

fn reap_cached_daemon_sessions_with(
    snapshot: &mut SidebarSnapshot,
    runtime: &RuntimePaths,
    frame_panes: Option<&[crate::pane::PaneRef]>,
) {
    let cache = super::refresh::read_daemon_reap(runtime, crate::utils::time::unix_now_ms())
        .unwrap_or_default();
    snapshot.reap_runtime(crate::store::snapshot::RuntimeReapInputs {
        daemon_pids: &cache.daemon_pids,
        loaded: cache.loaded.as_ref(),
        frame_panes,
    });
}

fn read_published_agent_projection(
    snapshot: &SidebarSnapshot,
    frame_panes: Vec<crate::pane::PaneRef>,
    runtime: &RuntimePaths,
    session: &str,
) -> (
    Vec<crate::pane::PaneRef>,
    super::agent_projection::AgentProjection,
) {
    let panes = snapshot.card_admitted_live_panes(frame_panes);
    let projection = super::agent_projection::read_published(runtime, session, &panes);
    (panes, projection)
}
