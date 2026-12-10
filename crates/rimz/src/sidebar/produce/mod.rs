//! Host-owned production and private one-shot inspection.
//!
//! `produce_workspace_snapshot` folds the event-fresh store rollup over the host's retained pane
//! frame and agent projection, plus group roots, sidecars, and published heavy lanes. The fetch
//! worker reuses these inputs for its fast fold, sharing sampled folds with the refresher and
//! attachments. [`produce_snapshot_with_refresh`] computes a private pane frame and projection,
//! refreshing heavy lanes between two folds without publishing the host-owned inputs.
//!
//! The module is read-only on store truth. Every write is cache-class via
//! `write_temp_then_rename_cache`, rebuilt from truth rather than truth itself. `cargo xtask
//! invariants` rejects store-writer, run-wake, and broker imports under this subtree.
//! Passive publication reads and the shared fold core live in [`super::consumer`]; the performance
//! model is in [docs/internals/performance.md](../../../../../docs/internals/performance.md).

pub(crate) mod git;
pub mod hosting;
mod metrics;
mod panes;
pub(crate) mod tab_status;

pub(crate) use panes::PaneProducer;
pub use panes::repaired_pane_frame_for_binding;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use crate::ids::{AgentKind, AgentSessionId, MuxName, PaneId};
use crate::sidebar::agent_projection::{
    AgentProjection, AgentProjectionPublication, AgentProjectionState, LocalSessionInputs,
    WiredAgentProjection,
};
use crate::sidebar::consumer::{RollupCursor, fold_workspace, rollup_snapshot};
use crate::sidebar::enrich::{FoldOpts, WorkspaceSnapshot, enrich, enrich_workspace};
use crate::sidebar::frame::PaneFrame;
use crate::sidebar::refresh::refresh_heavy_lanes;
use crate::store::snapshot::{PaneAgent, RowCard, SidebarSnapshot, SnapshotErr};
use crate::{ResolvedWorkspace, RuntimePaths, StatePaths, Store};

#[derive(Debug, thiserror::Error)]
pub enum ProduceErr {
    /// The deterministic pane fixture (`RIMZ_TEST_PANE_LIST`) was requested
    /// but unreadable — a test-seam failure, never a production state.
    #[error("reading RIMZ_TEST_PANE_LIST {path}: {reason}")]
    Fixture { path: PathBuf, reason: String },
    /// Pane discovery failed: no live session to enumerate, or the mux errored.
    #[error(transparent)]
    PaneDiscovery(#[from] crate::mux::MuxErr),
    /// The mux returned an Ok-but-implausible pane frame and no prior frame was
    /// available to hold.
    #[error("pane frame rejected: {0:?}")]
    FrameRejected(crate::diag::record::FrameRejectReason),
    /// The store rollup could not be read or projected.
    #[error(transparent)]
    Rollup(#[from] SnapshotErr),
    /// State or runtime paths could not be prepared for the workspace.
    #[error(transparent)]
    Path(#[from] crate::disk::paths::PathErr),
    /// The cached store snapshot fallback could not be read.
    #[error(transparent)]
    Store(#[from] crate::store::StoreErr),
}

pub(crate) type Result<T> = std::result::Result<T, ProduceErr>;

/// The host's session and freshness floors.
/// `min_pane_cache_ms` rejects an older retained pane observation;
/// `min_roots_cache_ms` rejects an older worktree-roots enumeration;
/// `min_topology_produced_at_ms` requires the backend's underlying topology
/// cache to be at least that new (issuing a bounded Zellij dump when stale).
#[derive(Clone, Debug)]
pub struct ProduceOptions {
    pub mux: MuxName,
    pub session_name: String,
    /// The frame-validation witness pane, not a workspace row exclusion.
    pub exclude: Option<PaneId>,
    pub min_pane_cache_ms: Option<u64>,
    pub min_roots_cache_ms: Option<u64>,
    pub min_topology_produced_at_ms: Option<u64>,
    pub hibernated_panes: HashSet<PaneId>,
    /// Every agent-bound pane from the fast fold, including unrendered live panes.
    pub agent_panes: HashSet<PaneId>,
    pub diag: crate::diag::DiagSink,
}

#[derive(Clone, Debug)]
pub struct InspectOptions {
    pub target: Option<(MuxName, String)>,
    pub exclude: Option<PaneId>,
    pub min_pane_cache_ms: Option<u64>,
}

#[derive(Clone)]
pub struct HostInputs {
    pub(crate) frame: Arc<PaneFrame>,
    projection: Arc<AgentProjectionPublication>,
}

impl HostInputs {
    pub(crate) fn seeded(
        producer: &PaneProducer,
        session: &str,
        projection: Option<AgentProjectionPublication>,
    ) -> Option<Self> {
        Some(Self {
            frame: Arc::clone(producer.prior.as_ref()?),
            projection: Arc::new(projection.unwrap_or_else(|| AgentProjectionPublication {
                session_name: session.to_owned(),
                ..Default::default()
            })),
        })
    }

    #[cfg(feature = "testkit")]
    pub fn from_frame(frame: PaneFrame) -> Self {
        Self {
            projection: Arc::new(AgentProjectionPublication {
                session_name: frame.session_name.clone(),
                ..Default::default()
            }),
            frame: Arc::new(frame),
        }
    }
    pub(crate) fn fold(
        inputs: Option<&Self>,
        cursor: &mut RollupCursor,
        state: &StatePaths,
        runtime: &RuntimePaths,
    ) -> Result<WorkspaceSnapshot> {
        #[cfg(any(test, feature = "testkit"))]
        crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::HostFold);
        let base = rollup_snapshot(state, cursor)?;
        let projection = inputs.map_or_else(AgentProjection::default, |inputs| {
            let panes = base.card_admitted_live_panes(inputs.frame.to_pane_refs(), None);
            crate::sidebar::agent_projection::project_published(
                &inputs.projection,
                &LocalSessionInputs::from_panes(&panes),
            )
        });
        Ok(fold_workspace(
            base,
            inputs.map(|inputs| inputs.frame.as_ref()),
            projection,
            state,
            runtime,
            None,
        ))
    }
}

#[cfg(feature = "testkit")]
pub(crate) fn publish_test_pane_frame(
    runtime: &RuntimePaths,
    frame: &PaneFrame,
) -> crate::disk::atomic::Result<()> {
    crate::disk::atomic::write_temp_then_rename_cache(&runtime.pane_frame_path(), frame)
}

/// Retained bench/performance producer for the real host pipeline, without renderer delivery.
#[cfg(feature = "testkit")]
pub struct SnapshotProducer {
    panes: PaneProducer,
    projection: AgentProjectionState,
}

#[cfg(feature = "testkit")]
impl SnapshotProducer {
    pub fn seeded(runtime: &RuntimePaths, session: &str) -> Self {
        Self {
            panes: PaneProducer::seeded(runtime, session),
            projection: AgentProjectionState::default(),
        }
    }

    /// Adopts the pane frame published now as this producer's pane prior, read the way
    /// [`Self::seeded`] reads it, and keeps the projection and every other retained field. A
    /// producer reads the published frame only when it is built, so a caller that republishes
    /// the frame and then produces again on a producer that already produced calls this right
    /// after the republish.
    pub fn adopt_published_frame(&mut self, runtime: &RuntimePaths, session: &str) {
        self.panes.prior = panes::published_prior(runtime, session);
    }
}

#[cfg(feature = "testkit")]
pub fn produce_snapshot(
    cursor: &mut RollupCursor,
    state: &StatePaths,
    runtime: &RuntimePaths,
    opts: &ProduceOptions,
    producer: &mut SnapshotProducer,
) -> Result<SidebarSnapshot> {
    let produced = produce_workspace_snapshot(
        cursor,
        state,
        runtime,
        opts,
        &mut producer.panes,
        &mut producer.projection,
        &mut None,
    )?;
    Ok(crate::sidebar::enrich::project_local(
        produced.workspace,
        Some(&produced.inputs.frame),
        opts.exclude.as_ref(),
    ))
}

pub(crate) struct ProducedWorkspaceSnapshot {
    pub(crate) workspace: WorkspaceSnapshot,
    pub(crate) inputs: HostInputs,
}

/// Assemble the producer inputs and run the shared enrichment spine. This owns the root
/// enumeration; heavy refreshes live in [`crate::sidebar::refresh`].
///
/// - Group roots: a repo room's worktree checkouts, cached under `WORKTREE_ROOTS_TTL` and refused
///   below the session-boundary freshness floor (`min_roots_cache_ms`) so a new checkout's first
///   agent re-enumerates immediately while a pane-frame-only focus refresh leaves roots on their
///   TTL. Directory rooms get git roots from each git-backed row's resolved worktree during the row
///   fold.
/// - The per-machine config loads once (best-effort; a read failure falls back to defaults, so
///   display preference is enrichment, never a precondition).
pub(crate) fn produce_workspace_snapshot(
    cursor: &mut RollupCursor,
    state: &StatePaths,
    runtime: &RuntimePaths,
    opts: &ProduceOptions,
    producer: &mut PaneProducer,
    projection_state: &mut AgentProjectionState,
    inputs: &mut Option<HostInputs>,
) -> Result<ProducedWorkspaceSnapshot> {
    producer.hibernated_panes.clone_from(&opts.hibernated_panes);
    producer.agent_panes.clone_from(&opts.agent_panes);
    let frame = producer.tick(
        runtime,
        opts.mux,
        &opts.session_name,
        opts.min_pane_cache_ms,
        opts.min_topology_produced_at_ms,
        opts.exclude.as_ref(),
        &opts.diag,
    )?;
    let retained = inputs.get_or_insert_with(|| HostInputs {
        frame: Arc::clone(&frame),
        projection: Arc::new(
            projection_state
                .last_published()
                .cloned()
                .unwrap_or_default(),
        ),
    });
    retained.frame = frame;
    let snapshot = rollup_snapshot(state, cursor)?;
    let panes = snapshot.card_admitted_live_panes(retained.frame.to_pane_refs(), None);
    let config = crate::config::MachineConfig::load_lenient();
    let session_inputs = LocalSessionInputs::from_panes(&panes);
    let pane_demands = session_inputs.pane_demands(&snapshot, &panes);
    let projection = crate::sidebar::agent_projection::probe(
        state,
        &opts.session_name,
        session_inputs,
        &pane_demands,
        &config,
    );
    let workspace = apply_probed_projection(
        snapshot,
        state,
        runtime,
        opts,
        config,
        projection,
        projection_state,
        retained,
    );
    Ok(ProducedWorkspaceSnapshot {
        workspace,
        inputs: retained.clone(),
    })
}

/// The producer's step from a probed projection to its fold. Open and ended
/// local-session waits are reconciled onto per-session context sidecars and the
/// watched-wait memory is replaced before publishing or folding, so this pass's
/// fold and any reader that opens the publication before sidecars see both open
/// waits and wait releases beside the updated observation list, and the memory
/// advances regardless of publish outcome.
#[expect(
    clippy::too_many_arguments,
    reason = "producer step inputs assembled once in produce_workspace_snapshot"
)]
fn apply_probed_projection(
    snapshot: SidebarSnapshot,
    state: &StatePaths,
    runtime: &RuntimePaths,
    opts: &ProduceOptions,
    config: Arc<crate::config::MachineConfig>,
    projection: AgentProjectionPublication,
    projection_state: &mut AgentProjectionState,
    retained: &mut HostInputs,
) -> WorkspaceSnapshot {
    crate::sidebar::agent_projection::reconcile_observed_waits(
        runtime,
        &snapshot.agents,
        projection_state,
        &projection,
        snapshot.now,
    );
    crate::sidebar::agent_projection::publish_if_changed(runtime, &projection, projection_state);
    retained.projection = Arc::new(projection);
    let store = Store::open_existing(state.clone(), runtime.clone());
    let roots = producer_roots(&snapshot, runtime, opts.min_roots_cache_ms);
    let agent_projection = crate::sidebar::agent_projection::project_published(
        &retained.projection,
        &retained.projection.inputs,
    );
    enrich_workspace(
        snapshot,
        Some(&retained.frame),
        state,
        runtime,
        store.as_ref(),
        FoldOpts {
            producing: true,
            fresh_roots: roots,
            config: Some(config),
            lanes: None,
            agent_projection,
        },
        &opts.diag,
    )
}

pub(crate) fn live_roster_from_snapshot(
    snapshot: &SidebarSnapshot,
) -> BTreeSet<(AgentKind, AgentSessionId)> {
    let rendered_agent_panes = snapshot
        .rows()
        .filter(|row| matches!(&row.card, RowCard::Agent(_)))
        .filter_map(|row| row.pane.as_ref().map(|pane| pane.pane_id.clone()))
        .collect::<HashSet<_>>();
    snapshot
        .agent_panes
        .iter()
        .filter(|pane_agent| {
            rendered_agent_panes.contains(&pane_agent.pane_id)
                || pane_agent.agent_id.as_ref().is_some_and(|agent_id| {
                    snapshot.agents.iter().any(|agent| {
                        agent.kind == pane_agent.kind
                            && &agent.agent_id == agent_id
                            && agent.is_launched_child()
                    })
                })
        })
        .filter_map(|agent| {
            agent
                .agent_id
                .clone()
                .map(|agent_id| (agent.kind.clone(), agent_id))
        })
        .filter(|(_, agent_id)| !agent_id.is_provisional())
        .filter(|(_, agent_id)| !agent_id.as_str().is_empty())
        .collect()
}

/// Inspect privately: read panes once, fold to derive heavy-lane inputs, refresh, then refold the
/// original rollup and same frame with the returned lane values.
pub fn produce_snapshot_with_refresh(
    cursor: &mut RollupCursor,
    state: &StatePaths,
    runtime: &RuntimePaths,
    opts: &InspectOptions,
) -> Result<SidebarSnapshot> {
    let framed: Option<Result<_>> = opts.target.as_ref().map(|(mux, session)| {
        let frame = panes::read_pane_frame(
            runtime,
            *mux,
            session,
            opts.exclude.as_ref(),
            &crate::diag::DiagSink::disabled(),
        )?;
        Ok((rollup_snapshot(state, cursor)?, frame))
    });
    let (snapshot, frame) = match framed.transpose() {
        Ok(Some((snapshot, frame))) => (snapshot, Some(frame)),
        fallback => {
            if let Err(error) = fallback {
                tracing::warn!(%error, "pane discovery failed; falling back to the frameless rollup");
            }
            *cursor = RollupCursor::new();
            (rollup_snapshot(state, cursor)?, None)
        }
    };
    Ok(enrich_with_refresh(
        snapshot,
        frame,
        state,
        runtime,
        opts,
        crate::config::MachineConfig::load_lenient(),
        |folded, unreaped_agents, config| {
            refresh_heavy_lanes(
                folded,
                unreaped_agents,
                state,
                runtime,
                config,
                crate::agents::spending::service::SpendingServiceStartup::OneShot,
                crate::sidebar::refresh::git_stats::GitPass::OneShot,
                &crate::diag::DiagSink::disabled(),
                &mut Default::default(),
            )
        },
    ))
}

/// Resolve recipients over a private fresh pane read and the event-fresh rollup,
/// without the render spine. Just-started sessionless panes are addressable after
/// one enumeration; unavailable muxes or failed discovery fall back to stamped
/// panes. A failed read records a resolution fallback only while the session is
/// live on the probed backend or its liveness cannot be determined.
pub fn resolution_snapshot(
    workspace: &ResolvedWorkspace,
    store: &Store,
    mux: Option<MuxName>,
) -> Result<SidebarSnapshot> {
    let mux = mux
        .or_else(|| crate::mux::auto_detect_backend(None).ok())
        // A deterministic pane fixture stands in for the mux in tests; produce
        // reads it without touching the real backend, so any mux value serves.
        .or_else(|| pane_fixture_active().then_some(MuxName::Zellij));
    let Some(mux) = mux else {
        return rollup_resolution_snapshot(store);
    };
    let state = StatePaths::for_project_root(&workspace.project_root)?;
    let runtime = RuntimePaths::for_project_root(&workspace.project_root)?;
    let diag = crate::diag::DiagSink::for_workspace(
        workspace.workspace_id.clone(),
        workspace.session_name.clone(),
        None,
    );
    let result = panes::read_pane_frame(&runtime, mux, &workspace.session_name, None, &diag)
        .and_then(|frame| {
            let snapshot = rollup_snapshot(&state, &mut RollupCursor::new())?;
            let mut snapshot = fold_resolution_frame(
                snapshot,
                frame,
                None,
                crate::sidebar::agent_projection::probe_current(),
                &runtime,
            );
            crate::harness::hibernate::project_hibernation(&mut snapshot, &state, &runtime);
            Ok(snapshot)
        });
    match result {
        Ok(snapshot) => Ok(snapshot),
        Err(err) => {
            // Failed discovery uses the rollup's stamped panes. An absent or exited
            // session is expected; live or unknown liveness stays diagnostic.
            if !matches!(
                crate::mux::backend_for(mux).session_liveness(&workspace.session_name),
                Ok(crate::mux::SessionLiveness::Absent | crate::mux::SessionLiveness::Exited)
            ) {
                diag.emit(crate::diag::record::DiagEvent::ResolutionFallback {
                    reason: err.to_string(),
                });
            }
            rollup_resolution_snapshot(store)
        }
    }
}

/// The no-frame fallback: the rollup, with `agent_panes` synthesized from each
/// registered session's stamped pane. Without a live frame there is nothing to
/// cwd-bind or verify, so launch placeholders stay pane-less and only registered
/// sessions that already carry a pane are reachable.
fn rollup_resolution_snapshot(store: &Store) -> Result<SidebarSnapshot> {
    let mut snapshot = store.snapshot_cached()?;
    snapshot.agent_panes = snapshot
        .agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent())
        .filter(|agent| !agent.agent_id.is_provisional())
        .filter_map(|agent| {
            let pane = agent.pane.as_ref()?;
            Some(PaneAgent {
                checkout: agent.lane_checkout().map(ToOwned::to_owned),
                root_lane: agent.root_lane,
                lane: agent.lane.clone(),
                kind: agent.kind.clone(),
                kind_ordinal: agent.kind_ordinal,
                name: agent.name.clone(),
                name_explicit: agent.name_explicit,
                profile: agent.profile.clone(),
                role: agent.role.clone(),
                channel: agent.channel.clone(),
                agent_id: Some(agent.agent_id.clone()),
                pane_id: pane.pane_id.clone(),
                pane_pid: pane.pane_pid,
                worktree_path: agent.worktree_path.clone(),
                worktree_branch: agent.worktree_branch.clone(),
            })
        })
        .collect::<Vec<_>>()
        .into();
    crate::harness::hibernate::project_hibernation(
        &mut snapshot,
        store.paths(),
        store.runtime_paths(),
    );
    Ok(snapshot)
}

/// Refresh heavy caches from an acquired worker fold and its matching frame, without refolding
/// or reading panes. The host bounds sample age before calling; a cold fold may be frameless.
pub fn refresh_producer_caches(
    workspace: WorkspaceSnapshot,
    frame: Option<&PaneFrame>,
    state: &StatePaths,
    runtime: &RuntimePaths,
    diag: &crate::diag::DiagSink,
    refresh_state: &mut crate::sidebar::refresh::ProducerRefreshState,
) -> Result<()> {
    let base = crate::sidebar::enrich::project_local(workspace, frame, None);
    let config = crate::config::MachineConfig::load_lenient();
    let _ = refresh_heavy_lanes(
        &base,
        &base.agents,
        state,
        runtime,
        &config,
        crate::agents::spending::service::SpendingServiceStartup::HostEligible,
        crate::sidebar::refresh::git_stats::GitPass::Host,
        diag,
        refresh_state,
    );
    Ok(())
}

/// Whether the deterministic pane fixture is active. The `--no-produce`
/// consumer read defers to the produce path while a fixture stands in for the
/// mux, so deterministic tests never read the shared pane cache.
pub fn pane_fixture_active() -> bool {
    crate::utils::env::var_os("RIMZ_TEST_PANE_LIST").is_some_and(|value| !value.is_empty())
}

fn fold_resolution_frame(
    mut snapshot: SidebarSnapshot,
    frame: PaneFrame,
    exclude: Option<&PaneId>,
    wired: WiredAgentProjection,
    runtime: &RuntimePaths,
) -> SidebarSnapshot {
    crate::store::agent_context::attach_rest_certificates(
        runtime,
        Arc::make_mut(&mut snapshot.agents).iter_mut(),
    );
    snapshot.wired_kinds = wired.kinds;
    snapshot.untracked_kinds = wired.untracked;
    snapshot.wired_default_models = wired.default_models;
    snapshot.panes_produced_at_ms = Some(frame.produced_at_ms);
    snapshot.panes_observed_at_ms = Some(frame.observed_at_ms);
    let panes = frame.to_pane_refs();
    super::enrich::fill_own_lanes(&mut snapshot, &panes, &[]);
    snapshot.with_live_panes(panes, exclude)
}

/// The `RIMZ_TEST_PANE_LIST` fixture: a JSON pane list standing in for the
/// mux. Resolved here, inside the produce entry, so the CLI and the in-process
/// fetch worker honor it identically — one deterministic seam for the journey
/// and integration suites.
fn pane_list_fixture() -> Result<Option<Vec<crate::pane::PaneRef>>> {
    let Some(path) =
        crate::utils::env::var_os("RIMZ_TEST_PANE_LIST").filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    let bytes = std::fs::read(&path).map_err(|source| ProduceErr::Fixture {
        path: path.clone(),
        reason: source.to_string(),
    })?;
    let panes = serde_json::from_slice(&bytes).map_err(|source| ProduceErr::Fixture {
        path,
        reason: source.to_string(),
    })?;
    Ok(Some(panes))
}

fn enrich_with_refresh(
    snapshot: SidebarSnapshot,
    frame: Option<PaneFrame>,
    state: &StatePaths,
    runtime: &RuntimePaths,
    opts: &InspectOptions,
    config: Arc<crate::config::MachineConfig>,
    refresh: impl FnOnce(
        &SidebarSnapshot,
        &[crate::agents::AgentState],
        &crate::config::MachineConfig,
    ) -> crate::sidebar::refresh::RefreshedLanes,
) -> SidebarSnapshot {
    let roots = producer_roots(&snapshot, runtime, opts.min_pane_cache_ms);
    let store = Store::open_existing(state.clone(), runtime.clone());
    let diag = crate::diag::DiagSink::disabled();
    let agent_projection = match frame.as_ref() {
        Some(frame) => {
            let panes = snapshot.card_admitted_live_panes(frame.to_pane_refs(), None);
            let session_inputs = LocalSessionInputs::from_panes(&panes);
            let pane_demands = session_inputs.pane_demands(&snapshot, &panes);
            let publication = crate::sidebar::agent_projection::probe(
                state,
                &frame.session_name,
                session_inputs,
                &pane_demands,
                &config,
            );
            crate::sidebar::agent_projection::project_published(
                &publication,
                &LocalSessionInputs::from_panes(&panes),
            )
        }
        None => AgentProjection {
            wiring: crate::sidebar::agent_projection::probe_current(),
            local_sessions: Vec::new(),
        },
    };
    let folded = enrich(
        snapshot.clone(),
        frame.as_ref(),
        state,
        runtime,
        store.as_ref(),
        opts.exclude.as_ref(),
        FoldOpts {
            producing: false,
            fresh_roots: roots.clone(),
            config: Some(config.clone()),
            lanes: None,
            agent_projection: agent_projection.clone(),
        },
        &diag,
    );
    // The intermediate fold applies the published daemon-reap cache. Probe from
    // the unreaped rollup so one-shot CLI refresh keeps the pre-split semantics:
    // a stale reap cache cannot hide the only daemon-mode Codex session that
    // should trigger a fresh `thread/loaded/list` read.
    let refreshed = refresh(&folded, &snapshot.agents, &config);
    crate::sidebar::enrich::reset_read_checks();
    enrich(
        snapshot,
        frame.as_ref(),
        state,
        runtime,
        store.as_ref(),
        opts.exclude.as_ref(),
        FoldOpts {
            producing: true,
            fresh_roots: roots,
            config: Some(config),
            lanes: Some(&refreshed),
            agent_projection,
        },
        &diag,
    )
}

fn producer_roots(
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    min_roots_cache_ms: Option<u64>,
) -> Option<(Vec<PathBuf>, BTreeMap<PathBuf, String>)> {
    snapshot.project_root.clone().map(|root| {
        git::project_group_roots(&root, snapshot.root_class, runtime, min_roots_cache_ms)
    })
}

/// Test fixtures shared by the produce submodules' unit suites.
#[cfg(test)]
pub(crate) mod test_support {
    /// A pane with the given id, command, and cwd; other fields are irrelevant
    /// to the helpers under test.
    pub(crate) fn pane(id: &str, command: Option<&str>, cwd: Option<&str>) -> crate::pane::PaneRef {
        crate::pane::PaneRef {
            pane_id: crate::ids::PaneId::from_parts(crate::ids::MuxName::Zellij, id),
            session_name: "s".to_owned(),
            view_id: None,
            view_kind: None,
            view_name: None,
            title: None,
            is_floating: false,
            command: command.map(ToOwned::to_owned),
            foreground_cmdline: None,
            spawn_command: None,
            cwd: cwd.map(ToOwned::to_owned),
            pane_pid: None,
            pane_process_start: None,
            hosted_agent_kind: None,
            hosted_agent_process_start: None,
            resumed_session_id: None,
            elevated_agent: None,
            first_seen_at_ms: None,
        }
    }
}

#[cfg(test)]
mod tests;
