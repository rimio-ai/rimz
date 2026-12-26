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

pub(crate) fn room_logins_in_use(runtime: &RuntimePaths) -> crate::agents::RoomLoginSet {
    let agents = StatePaths::for_workspace(runtime.workspace_id.clone())
        .ok()
        .and_then(|paths| Store::open_existing(paths, runtime.clone()))
        .and_then(|store| store.snapshot_cached().ok())
        .map(|snapshot| snapshot.agents)
        .unwrap_or_default();
    crate::agents::RoomLoginSet::for_runtime(runtime).with_agents(&agents)
}

#[derive(Clone, Debug)]
pub struct Store {
    inner: Arc<StoreInner>,
    ingress: Option<(crate::ids::EventId, jiff::Timestamp)>,
    hook_transaction: Option<Arc<writer::HookTransaction>>,
    frame_read: Option<Arc<Mutex<FrameRead>>>,
}

#[derive(Debug, Default)]
struct FrameRead {
    key: Option<(event_log::LogExtent, usize)>,
    rollup: Option<Arc<snapshot::Rollup>>,
    snapshot: Option<SidebarSnapshot>,
}

impl FrameRead {
    fn rollup(
        &mut self,
        paths: &StatePaths,
        pending: &[EventEnvelope],
    ) -> snapshot::Result<Arc<snapshot::Rollup>> {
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
    fn from_parts(mut paths: StatePaths, mut runtime: RuntimePaths) -> Self {
        runtime.bind_state_locks(&paths);
        paths.bind_runtime_checkpoint(&runtime);
        Self {
            inner: Arc::new(StoreInner { paths, runtime }),
            ingress: None,
            hook_transaction: None,
            frame_read: None,
        }
    }

    pub fn open(paths: StatePaths, runtime: RuntimePaths) -> Result<Self> {
        crate::disk::paths::check_workspace_layout(&paths.root)?;
        let store = Self::from_parts(paths, runtime);
        store.paths().ensure_dirs()?;
        store.runtime_paths().ensure_dirs()?;
        crate::workspace::record::sync_host_pid_ns_authority(&store.paths().workspace_record);
        Ok(store)
    }

    #[must_use]
    pub fn open_existing(paths: StatePaths, runtime: RuntimePaths) -> Option<Self> {
        if crate::workspace::record::read(&paths.workspace_record).is_err() {
            return None;
        }
        Some(Self::from_parts(paths, runtime))
    }

    pub fn paths(&self) -> &StatePaths {
        &self.inner.paths
    }

    pub(crate) fn hook_ingress_id(&self) -> Option<&crate::ids::EventId> {
        self.ingress.as_ref().map(|(id, _)| id)
    }

    pub(crate) fn hook_ingress_at(&self) -> Option<jiff::Timestamp> {
        self.ingress.as_ref().map(|(_, at)| *at)
    }

    pub fn runtime_paths(&self) -> &RuntimePaths {
        &self.inner.runtime
    }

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

    pub fn audit_rows(&self) -> Result<runtime::AuditRows> {
        Ok(runtime::AuditRows::new(
            self.pending_rollup()?.agents.clone(),
        ))
    }

    pub fn snapshot(&self) -> Result<SidebarSnapshot> {
        if self.hook_transaction.is_some() {
            let rollup = self.pending_rollup()?;
            return Ok(snapshot::assemble(
                &self.inner.paths,
                rollup.as_ref(),
                RuntimeScope::Runtime,
            ));
        }
        let rollup = snapshot::catch_up_rollup(&self.inner.paths)?;
        Ok(snapshot::assemble(
            &self.inner.paths,
            &rollup,
            RuntimeScope::Runtime,
        ))
    }

    pub fn snapshot_cached(&self) -> Result<SidebarSnapshot> {
        self.snapshot_with_context(|_, _| true)
    }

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

    pub(crate) fn rows_with_live_context<'a>(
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

    pub(crate) fn snapshot_with_context(
        &self,
        mut select: impl FnMut(&AgentKind, &AgentSessionId) -> bool,
    ) -> Result<SidebarSnapshot> {
        let mut snapshot = self.cached_snapshot_raw()?;
        raised::attach(&mut snapshot.agents, self.paths());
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
                None => snapshot::assemble(
                    self.paths(),
                    memo.rollup(self.paths(), &pending)?.as_ref(),
                    RuntimeScope::Runtime,
                ),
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

    fn frame_read(&self, pending: &[EventEnvelope]) -> Result<Option<MutexGuard<'_, FrameRead>>> {
        let Some(memo) = &self.frame_read else {
            return Ok(None);
        };
        let mut memo = memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = snapshot::lifecycle_log_generation(self.paths());
        let offset = event_log::log_len(&self.paths().events_log)?;
        let key = (event_log::LogExtent { generation, offset }, pending.len());
        if memo.key != Some(key) {
            *memo = FrameRead {
                key: Some(key),
                ..Default::default()
            };
        }
        Ok(Some(memo))
    }

    fn pending_rollup(&self) -> Result<Arc<snapshot::Rollup>> {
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

    pub fn is_pending_recovery(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> bool {
        pending_recovery::read(&self.inner.paths.pending_recovery)
            .contains(&(kind.clone(), agent_id.clone()))
    }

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
                    .events
                    .clone()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
