//! Durable workspace state — the [`Store`] handle, core errors, paths, and
//! lock-free reads. Snapshot schema lives under [`snapshot`]; mutation
//! vocabulary and write choreography live under [`writer`].
//!
//! Module split (the local contract lives in `AGENTS.md` beside this file):
//!
//! ```text
//! store/            file primitives live in sibling module `disk/`
//!   event_log.rs    framed append-log façade
//!   event_log/      frame codec, rotation, recovery, unit tests
//!   follow.rs       read-only lifecycle event-log follower
//!   message.rs     durable message vocabulary and selection
//!   message/       queue and history codec
//!   sidecar.rs      shared stat-gated enrichment sidecar store
//!   active_time.rs   grace-capped per-session working-time accumulator
//!   session_death.rs shared store-provable session death rules
//!   writer.rs       mutation vocabulary + choreography: lock → write → append → wait → publish
//!   writer/         debounce, lifecycle policy, publish, queue, reap, reset
//!   gc.rs           maintenance façade
//!   gc/             runtime collection and dead-workspace pruning
//!   snapshot/       reduced snapshot rebuild
//!     fold.rs       resumable event-log rollup + carryover
//!     project.rs    agent-lifecycle reducer
//!     panes.rs      pane binding + own/daemon view; lazy pairing in panes/
//!     process.rs    non-agent process rows; command classifier in process/
//!     view.rs       sidebar view-model façade; live/group/provider projection in view/
//!     assemble.rs   read entry points + fresh-latest fast path
//! ```
//!
//! [`Store`] is a `Clone`able handle around `Arc<StoreInner>`. This file is
//! the handle: types, constructor, accessors, and the lock-free read methods.
//! Every mutator lives in `writer.rs` and takes the workspace lock for its
//! critical section — there is no in-process actor. Cross-process
//! serialization is the workspace lock's job; every writer is a short-lived
//! CLI process serialized through `workspace.lock` (flock).

pub mod active_time;
pub mod agent_context;
pub mod auto_approve;
pub mod call;
pub mod event;
pub mod event_log;
pub mod follow;
pub mod gc;
pub mod hibernate;
pub mod idle_stop;
pub mod ingress;
pub mod live_roster;
pub mod message;
pub mod mod_checkin;
pub(crate) mod notes;
pub(crate) mod pending_recovery;
pub mod raised;
pub mod run;
pub mod runtime;
pub(crate) mod session_death;
pub(crate) mod sidecar;
pub mod snapshot;
pub mod subagent_context;
pub mod workflow_run;
pub mod writer;

use std::borrow::Cow;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::disk::{lock, paths};
use crate::ids::{AgentKind, AgentSessionId};
use crate::store::event::EventEnvelope;
use crate::store::snapshot::SidebarSnapshot;

pub use crate::store::runtime::{RuntimeProjection, RuntimeScope};

/// Room defaults plus the cached live agents' account stamps.
pub(crate) fn room_logins_in_use(runtime: &RuntimePaths) -> crate::agents::RoomLoginSet {
    let agents = StatePaths::for_workspace(runtime.workspace_id.clone())
        .ok()
        .and_then(|paths| Store::open_existing(paths, runtime.clone()))
        .and_then(|store| store.snapshot_cached().ok())
        .map(|snapshot| snapshot.agents)
        .unwrap_or_default();
    crate::agents::RoomLoginSet::for_runtime(runtime).with_agents(&agents)
}

/// High-level handle to a workspace's durable state. Cheap to clone — the
/// inner state lives behind an `Arc`. Reads here are lock-free; every
/// mutator (in `writer.rs`) takes the workspace lock for its critical
/// section and writes through the `event_log` and `snapshot`
/// modules directly.
#[derive(Clone, Debug)]
pub struct Store {
    inner: Arc<StoreInner>,
    ingress: Option<(crate::ids::EventId, jiff::Timestamp)>,
    hook_transaction: Option<Arc<writer::HookTransaction>>,
    frame_read: Option<Arc<Mutex<FrameRead>>>,
}

/// Only the latest frame key is retained; ordinary handles never allocate this memo.
#[derive(Debug, Default)]
struct FrameRead {
    key: Option<(event_log::LogExtent, usize)>,
    rollup: Option<Arc<snapshot::PendingRollup>>,
    snapshot: Option<SidebarSnapshot>,
}

impl FrameRead {
    fn rollup(
        &mut self,
        paths: &StatePaths,
        pending: &[EventEnvelope],
    ) -> snapshot::Result<Arc<snapshot::PendingRollup>> {
        if let Some(rollup) = &self.rollup {
            return Ok(rollup.clone());
        }
        let rollup = Arc::new(snapshot::catch_up_with_pending(paths, pending)?);
        self.rollup = Some(rollup.clone());
        Ok(rollup)
    }
}

#[derive(Debug)]
struct StoreInner {
    paths: StatePaths,
    runtime: RuntimePaths,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreErr {
    #[error(transparent)]
    Path(#[from] paths::PathErr),
    #[error(transparent)]
    EventLog(#[from] event_log::EventLogErr),
    #[error(transparent)]
    MessageStore(#[from] message::MessageStoreErr),
    #[error(transparent)]
    RunStore(#[from] run::RunStoreErr),
    #[error(transparent)]
    CallStore(#[from] call::CallStoreErr),
    #[error(transparent)]
    WorkflowRunStore(#[from] workflow_run::WorkflowRunStoreErr),
    #[error(transparent)]
    Lock(#[from] lock::LockErr),
    #[error(transparent)]
    Snapshot(#[from] snapshot::SnapshotErr),
    #[error(transparent)]
    WorkspaceRecord(#[from] crate::workspace::record::WorkspaceRecordErr),
    #[error(transparent)]
    RoomLogin(#[from] Box<crate::agents::RoomLoginErr>),
    #[error("{0}")]
    AgentLaunchIdentity(String),
    #[error("cannot tune agent: {0}")]
    AgentTune(String),
    #[error(
        "swap refused: the session of @{agent} named for the swap is not the one that holds it, or the agent has ended; nothing was changed"
    )]
    SwapNotHolder { agent: String },
    #[error(
        "swap refused: @{agent} already has a restart or molt starting; wait until it registers or fails, then retry"
    )]
    SwapInFlight { agent: String },
    #[error(
        "swap refused: @{agent} has been restarted or molted as many times as one launch can carry; launch a new agent instead"
    )]
    SwapEpochOverflow { agent: String },
    #[error(
        "this room uses {kind} account `{current}`, not `{requested}`; switch it with `rimz accounts use {kind} {requested}`"
    )]
    RoomLoginsFrozen {
        kind: crate::ids::AgentKind,
        current: crate::ids::LoginName,
        requested: crate::ids::LoginName,
    },
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

pub(crate) type Result<T> = std::result::Result<T, StoreErr>;

impl Store {
    pub fn open(mut paths: StatePaths, mut runtime: RuntimePaths) -> Result<Self> {
        crate::disk::paths::check_workspace_layout(&paths.root)?;
        runtime.bind_state_locks(&paths);
        paths.bind_runtime_checkpoint(&runtime);
        paths.ensure_dirs()?;
        runtime.ensure_dirs()?;
        crate::workspace::record::sync_host_pid_ns_authority(&paths.workspace_record);
        Ok(Self {
            inner: Arc::new(StoreInner { paths, runtime }),
            ingress: None,
            hook_transaction: None,
            frame_read: None,
        })
    }

    /// Open a room with a readable workspace record without creating directories.
    #[must_use]
    pub fn open_existing(mut paths: StatePaths, mut runtime: RuntimePaths) -> Option<Self> {
        if crate::workspace::record::read(&paths.workspace_record).is_err() {
            return None;
        }
        runtime.bind_state_locks(&paths);
        paths.bind_runtime_checkpoint(&runtime);
        Some(Self {
            inner: Arc::new(StoreInner { paths, runtime }),
            ingress: None,
            hook_transaction: None,
            frame_read: None,
        })
    }

    pub fn paths(&self) -> &StatePaths {
        &self.inner.paths
    }

    pub fn hook_ingress_id(&self) -> Option<&crate::ids::EventId> {
        self.ingress.as_ref().map(|(id, _)| id)
    }

    /// When the hook frame this handle applies was received, for a fold that must tell a
    /// delayed hook from a later one.
    pub fn hook_ingress_at(&self) -> Option<jiff::Timestamp> {
        self.ingress.as_ref().map(|(_, at)| *at)
    }

    pub fn runtime_paths(&self) -> &RuntimePaths {
        &self.inner.runtime
    }

    /// Project the live runtime state (event-log agent rollup) for CLI read
    /// entry points and resume planning.
    ///
    /// Lock-free. The agent rollup resumes from the thread's held fold or the
    /// persisted fold base, so an in-flight tail frame a reader races is
    /// simply not folded yet — it can never drop a previously-folded event,
    /// and the write that completes the frame posts the wakeup that folds it.
    pub fn runtime_projection(
        &self,
        scope: runtime::RuntimeScope,
    ) -> Result<runtime::RuntimeProjection> {
        let rollup = self.pending_rollup()?;
        Ok(runtime::RuntimeProjection::from_parts(
            &rollup.agents,
            scope,
            rollup.resume_outcomes.clone(),
        ))
    }

    /// Borrow every durable row, without liveness filtering or derived molt marks.
    /// Role decisions need marked copies or [`Self::runtime_projection`] in
    /// [`RuntimeScope::Audit`].
    pub fn audit_rows(&self) -> Result<runtime::AuditRows> {
        Ok(runtime::AuditRows::new(
            self.pending_rollup()?.agents.clone(),
        ))
    }

    /// Build a fresh snapshot in memory (no disk write). Lock-free and
    /// O(delta): the rollup resumes from the thread's held fold or the
    /// persisted fold base.
    ///
    /// `focused_pane` and pane enrichment stay empty, since the sidebar fuses
    /// them in. A decision that needs focus reads the published sidebar snapshot
    /// or the mux focus anchor.
    pub fn snapshot(&self) -> Result<SidebarSnapshot> {
        if self.hook_transaction.is_some() {
            return Ok(snapshot::build_from_rollup(
                &self.inner.paths,
                self.pending_rollup()?.as_ref(),
            )?);
        }
        Ok(snapshot::build_from(&self.inner.paths)?)
    }

    /// Like [`Self::snapshot`] but O(1) in the common case: serve the pre-built
    /// `latest.json` rollup when its extent stamp matches the live log,
    /// falling back to a re-projection on a miss. The fast path is lock-free
    /// — it reads no event log and takes no lock — so a hot fleet's snapshot
    /// fetches never contend with the agent hooks appending events.
    /// `latest.json` publication is cadence-gated, and the cached view carries
    /// the runtime liveness expel as of its last publish: an owner that died
    /// since stays until the next append. A reader that decides on current
    /// liveness rechecks each row with [`runtime::agent_liveness`], as
    /// `harness::takeover::read` does. The extent stamp catches a
    /// fetch racing a just-appended event and re-projects instead. Cached
    /// snapshots also attach cache-class agent context so every address
    /// resolver sees the same rest certificates as pane ownership.
    /// Reads that need only selected context use [`Self::snapshot_with_context`].
    /// Attaching it reads every agent's sidecar, so the cost grows with the
    /// fleet: a per-hook path (Stop, prompt) reads its rows through
    /// `snapshot_with_context(|_, _| false)`.
    pub fn snapshot_cached(&self) -> Result<SidebarSnapshot> {
        self.snapshot_with_context(|_, _| true)
    }

    /// Read one row with its current context, copying only that row.
    /// Audit rows include ended sessions but carry no derived molt marks;
    /// role decisions use [`Self::runtime_projection`] with [`RuntimeScope::Audit`].
    pub fn agent_with_context(
        &self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        scope: RuntimeScope,
    ) -> Result<Option<crate::agents::AgentState>> {
        let rollup = self.pending_rollup()?;
        let row = match scope {
            RuntimeScope::Runtime => {
                let mut row = runtime::project_runtime_row(
                    &rollup.agents,
                    kind,
                    agent_id,
                    jiff::Timestamp::now(),
                );
                if let Some(row) = row.as_mut() {
                    raised::attach_slice(std::slice::from_mut(row), self.paths());
                }
                row
            }
            RuntimeScope::Audit => rollup.agents.find(kind, agent_id).cloned(),
        };
        let Some(mut row) = row else {
            return Ok(None);
        };
        snapshot::count_rows_materialized(1);
        let context = agent_context::read_for_keys(
            &self.inner.runtime,
            std::iter::once((kind.as_str(), agent_id.as_str())),
        );
        row.attach_context(context.into_iter().next().map(|record| record.context));
        Ok(Some(row))
    }

    /// Copies of the live `rows` with their current context, beside the ended
    /// rows borrowed raw. Reads only the live rows' sidecars, and none when
    /// every row has ended.
    pub fn rows_with_live_context<'a>(
        &self,
        rows: impl IntoIterator<Item = &'a crate::agents::AgentState>,
    ) -> Vec<Cow<'a, crate::agents::AgentState>> {
        let mut rows: Vec<_> = rows
            .into_iter()
            .map(|row| {
                if row.ended_at.is_some() {
                    return Cow::Borrowed(row);
                }
                snapshot::count_rows_materialized(1);
                Cow::Owned(row.clone())
            })
            .collect();
        let mut live_keys = rows
            .iter()
            .filter(|row| matches!(row, Cow::Owned(_)))
            .map(|row| (row.kind.as_str(), row.agent_id.as_str()))
            .peekable();
        if live_keys.peek().is_none() {
            return rows;
        }
        for record in agent_context::read_for_keys(&self.inner.runtime, live_keys) {
            let row = rows
                .iter_mut()
                .find(|row| row.kind == record.kind && row.agent_id == record.agent_id);
            if let Some(Cow::Owned(row)) = row {
                row.attach_context(Some(record.context));
            }
        }
        rows
    }

    /// The same cached rows and membership as [`Self::snapshot_cached`], with
    /// context attached only to selected `(kind, agent_id)` keys. Unselected
    /// rows stay raw. An empty selection performs no sidecar read and leaves
    /// this thread's sidecar parse cache intact.
    pub fn snapshot_with_context(
        &self,
        mut select: impl FnMut(&AgentKind, &AgentSessionId) -> bool,
    ) -> Result<SidebarSnapshot> {
        let snapshot = self.cached_snapshot()?;
        let mut keys = snapshot
            .agents
            .iter()
            .filter(|agent| select(&agent.kind, &agent.agent_id))
            .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str()))
            .peekable();
        if keys.peek().is_none() {
            return Ok(snapshot);
        }
        let context = agent_context::read_for_keys(&self.inner.runtime, keys);
        Ok(snapshot.with_agent_context(context))
    }

    fn cached_snapshot(&self) -> Result<SidebarSnapshot> {
        let mut snapshot = self.cached_snapshot_raw()?;
        raised::attach(&mut snapshot.agents, self.paths());
        Ok(snapshot)
    }

    fn cached_snapshot_raw(&self) -> Result<SidebarSnapshot> {
        let pending = self.pending_hook_events();
        let memo = self.frame_read(&pending)?;
        if let Some(mut memo) = memo {
            if let Some(snapshot) = &memo.snapshot {
                let mut snapshot = snapshot.clone();
                snapshot.now = jiff::Timestamp::now();
                return Ok(snapshot);
            }
            let snapshot = match self
                .hook_transaction
                .is_none()
                .then(|| snapshot::read_fresh_latest(self.paths()))
                .flatten()
            {
                Some(snapshot) => snapshot,
                None => snapshot::build_from_rollup(
                    self.paths(),
                    memo.rollup(self.paths(), &pending)?.as_ref(),
                )?,
            };
            memo.snapshot = Some(snapshot.clone());
            return Ok(snapshot);
        }
        if self.hook_transaction.is_none()
            && let Some(snapshot) = snapshot::read_fresh_latest(self.paths())
        {
            return Ok(snapshot);
        }
        self.snapshot()
    }

    /// [`Self::repair_event_log`] truncates without advancing the log generation. A torn log
    /// repaired and regrown to the same length could alias this key, but needs a concurrent
    /// repair by another process within this one frame; that narrow race is accepted.
    fn frame_read(&self, pending: &[EventEnvelope]) -> Result<Option<MutexGuard<'_, FrameRead>>> {
        let Some(memo) = &self.frame_read else {
            return Ok(None);
        };
        let mut memo = memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = snapshot::lifecycle_log_generation(self.paths());
        let offset = match std::fs::metadata(&self.paths().events_log) {
            Ok(meta) => meta.len(),
            Err(source) if source.kind() == io::ErrorKind::NotFound => 0,
            Err(source) => {
                return Err(StoreErr::Io {
                    path: self.paths().events_log.clone(),
                    source,
                });
            }
        };
        let key = (event_log::LogExtent { generation, offset }, pending.len());
        if memo.key != Some(key) {
            *memo = FrameRead {
                key: Some(key),
                ..Default::default()
            };
        }
        Ok(Some(memo))
    }

    fn pending_rollup(&self) -> Result<Arc<snapshot::PendingRollup>> {
        let pending = self.pending_hook_events();
        if let Some(mut memo) = self.frame_read(&pending)? {
            return Ok(memo.rollup(self.paths(), &pending)?);
        }
        Ok(Arc::new(snapshot::catch_up_with_pending(
            self.paths(),
            &pending,
        )?))
    }

    fn clear_frame_read(&self) {
        if let Some(memo) = &self.frame_read {
            *memo
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = FrameRead::default();
        }
    }

    /// Whether a rebirth parked this agent for the user's recovery decision
    /// and no settlement has resumed or ended it yet. Lock-free.
    pub fn is_pending_recovery(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> bool {
        pending_recovery::read(&self.inner.paths.pending_recovery)
            .contains(&(kind.clone(), agent_id.clone()))
    }

    /// Walk the event log, returning every parseable record and logging
    /// torn records at `warn`.
    pub fn read_events(&self) -> Result<Vec<EventEnvelope>> {
        Ok(event_log::read_all(&self.inner.paths.events_log)?)
    }

    fn pending_hook_events(&self) -> Vec<EventEnvelope> {
        self.hook_transaction
            .as_ref()
            .map(|transaction| {
                transaction
                    .tail
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0
                    .clone()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
