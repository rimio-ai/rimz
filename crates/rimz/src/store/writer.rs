use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tracing::warn;

use crate::agents::{AgentState, LaunchParams};
use crate::disk::{lock, paths::StatePaths};
use crate::ids::{AgentKind, AgentSessionId, EventId, RunId, WorkspaceId};
use crate::pane::{PaneRef, RuntimeOwner, RuntimeOwnerKind};
use crate::store::event::{
    AgentAttachPayload, AgentLaunchPayload, AgentLaunchState, AgentLaunchWarningsPayload,
    EventEnvelope, SignalEventPayload,
};
use crate::workspace::{ResolvedWorkspace, record};

use super::{Result, Store, StoreErr, event_log, message, pending_recovery, runtime, snapshot};

mod debounce;
mod lifecycle;
mod publish;
mod queue;
mod reap;
mod reset;

pub use lifecycle::{
    AgentLifecycleIntent, AgentLifecycleReceipt, DEFAULT_EVENT_LOG_ROTATE_BYTES, SideConversation,
};
#[cfg(test)]
pub(crate) use lifecycle::{PlannedLifecycleEvent, PlannedLifecycleEvents, plan_lifecycle_events};
pub(crate) use queue::{BlockerUpdate, DeliverySweepUpdate};
pub use queue::{
    BoundaryClaim, ConfirmedBatch, DeliveryAck, DeliveryAckMatch, DeliveryFailureDisposition,
    EditOutcome, MessageEdit, ResumeAttempt,
};

pub struct UnresolvedMessage<'a> {
    pub workspace_id: WorkspaceId,
    pub session_name: &'a str,
    pub address: &'a str,
    pub channel: Option<&'a crate::ids::LaneName>,
    pub sender: &'a crate::store::message::MessageSender,
    pub text_len: usize,
    pub reason: &'a str,
}

#[derive(Clone, Debug)]
pub struct WorkspaceRewriteOutcome {
    pub workspace_id: WorkspaceId,
    pub messages_rewritten: usize,
    pub events_rewritten: usize,
}

#[derive(Clone, Debug)]
pub struct EventLogRotationOutcome {
    pub rotation: event_log::RotationOutcome,
    pub pruned: event_log::PruneOutcome,
    pub carryover_agents: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentLaunchName {
    Mint,
    Soft(String),
    Explicit(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchLogin {
    RoomDefault,
    Pinned(crate::ids::LoginName),
}

impl From<Option<crate::ids::LoginName>> for LaunchLogin {
    fn from(pin: Option<crate::ids::LoginName>) -> Self {
        pin.map_or(Self::RoomDefault, Self::Pinned)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLaunchRequest {
    pub kind: AgentKind,
    pub login: LaunchLogin,
    pub agent_id: AgentSessionId,
    pub name: AgentLaunchName,
    pub launch: LaunchParams,
    pub run_id: Option<RunId>,
    pub prompt: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentLaunchIdentity {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    pub name: String,
    pub name_explicit: bool,
    pub launch: LaunchParams,
    pub run_id: Option<RunId>,
    pub prompt: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLaunchScope {
    pub session_name: String,
    pub cwd: PathBuf,
    pub branch: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLaunchBatch {
    identities: Vec<AgentLaunchIdentity>,
    scope: AgentLaunchScope,
}

impl AgentLaunchIdentity {
    pub fn launch_id(&self) -> &AgentSessionId {
        self.launch_id.as_ref().unwrap_or(&self.agent_id)
    }
}

const SWAP_NEVER_BOUND: &str = "this restart or molt was cancelled or failed before its replacement bound; the agent stays in its old session; do not retry this command";

pub const SWAP_BIND_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

pub(crate) const SWAP_RESERVATION_OPEN: std::time::Duration =
    crate::agents::AgentState::LAUNCH_RESERVATION_OPEN;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapAbort {
    Aborted,
    Ended,
    Cancelled,
    Bound,
}

impl AgentLaunchBatch {
    pub fn identities(&self) -> &[AgentLaunchIdentity] {
        &self.identities
    }

    pub fn scope(&self) -> &AgentLaunchScope {
        &self.scope
    }

    pub fn single_identity(&self) -> Result<&AgentLaunchIdentity> {
        match self.identities.as_slice() {
            [identity] => Ok(identity),
            identities => Err(StoreErr::AgentLaunchIdentity(format!(
                "expected one agent launch identity, got {}",
                identities.len()
            ))),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResetRecordsOutcome {
    pub runs_canceled: usize,
    pub state_entries_removed: usize,
    pub runtime_removed: bool,
    pub rotation: event_log::RotationOutcome,
    pub carryover_agents: usize,
    pub hard: bool,
}

struct Txn<'a> {
    paths: &'a StatePaths,
    ingress: Option<&'a (EventId, jiff::Timestamp)>,
    events: Vec<EventEnvelope>,
    force_publish: bool,
    staged: bool,
    staged_queue: Option<Vec<message::MessageRecord>>,
    staged_history: Vec<message::MessageRecord>,
}

impl Txn<'_> {
    fn append(&mut self, event: &EventEnvelope) -> Result<()> {
        self.append_batch(std::slice::from_ref(event))
    }

    fn append_batch(&mut self, events: &[EventEnvelope]) -> Result<()> {
        let start = self.events.len();
        self.events.extend(events.iter().cloned());
        if let Some((ingress, at)) = self.ingress {
            for event in &mut self.events[start..] {
                event.ingress = Some(ingress.clone());
                event.timestamp = *at;
            }
        }
        if !self.staged
            && let Err(err) = event_log::append_batch(&self.paths.events_log, &self.events[start..])
        {
            self.events.truncate(start);
            return Err(err.into());
        }
        Ok(())
    }

    fn force_publish(&mut self) {
        self.force_publish = true;
    }
}

#[derive(Debug, Default)]
pub(super) struct HookTransactionTail {
    pub(super) events: Vec<EventEnvelope>,
    pub(super) force_publish: bool,
    pub(super) queue: Option<Vec<message::MessageRecord>>,
    pub(super) history: Vec<message::MessageRecord>,
}

#[derive(Debug)]
pub(super) struct HookTransaction {
    _lock: lock::WorkspaceLock,
    pub(super) tail: std::sync::Mutex<HookTransactionTail>,
}

enum RollupInvalidation {
    Replace,
    Drop,
    Forget { replaced: bool },
}

fn remove_file_if_exists(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(StoreErr::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

impl Store {
    fn refresh_message_wake(&self, messages: &[message::MessageRecord], now: jiff::Timestamp) {
        let refresh = || -> Result<()> {
            let path = self.runtime_paths().message_wake_path();
            match message::queue_wake_deadline(messages, now) {
                Some(next) => crate::disk::atomic::write_temp_then_rename_cache(&path, &Some(next))
                    .map_err(message::MessageStoreErr::from)?,
                None => remove_file_if_exists(&path)?,
            }
            Ok(())
        };
        if let Err(error) = refresh() {
            tracing::warn!(
                %error,
                "cannot refresh the message wake stamp; the elder sweep may run late"
            );
        }
    }

    fn write_queue_and_history(
        &self,
        live: Option<&[message::MessageRecord]>,
        history: &[message::MessageRecord],
    ) -> Result<()> {
        if let Some(live) = live {
            message::write_queue(&self.inner.paths.messages_dir, live)?;
            self.refresh_message_wake(live, jiff::Timestamp::now());
        }
        if !history.is_empty()
            && let Err(error) =
                message::append_history_many(&self.inner.paths.message_history_dir, history)
        {
            tracing::warn!(%error, "cannot append terminal message history");
        }
        Ok(())
    }

    fn staged_hook_queue(&self) -> Option<Vec<message::MessageRecord>> {
        self.hook_transaction.as_ref().and_then(|transaction| {
            transaction
                .tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .queue
                .clone()
        })
    }

    pub fn for_hook_ingress(&self, ingress: EventId, at: jiff::Timestamp) -> Self {
        Self {
            ingress: Some((ingress, at)),
            frame_read: Some(std::sync::Arc::default()),
            ..self.clone()
        }
    }

    pub fn with_hook_transaction<T, E: From<StoreErr>>(
        &self,
        apply: impl FnOnce(&Self) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        if self.ingress.is_none() {
            return apply(self);
        }
        let transaction = std::sync::Arc::new(HookTransaction {
            _lock: lock::WorkspaceLock::acquire(&self.paths().workspace_lock)
                .map_err(StoreErr::from)?,
            tail: std::sync::Mutex::new(HookTransactionTail::default()),
        });
        let scoped = Self {
            hook_transaction: Some(transaction.clone()),
            ..self.clone()
        };
        let result = apply(&scoped)?;
        drop(scoped);
        let tail = std::mem::take(
            &mut *transaction
                .tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        self.write_queue_and_history(tail.queue.as_deref(), &tail.history)?;
        event_log::append_batch(&self.paths().events_log, &tail.events).map_err(StoreErr::from)?;
        if !tail.events.is_empty() {
            self.clear_frame_read();
        }
        drop(transaction);
        #[cfg(feature = "testkit")]
        crate::testkit::process_rendezvous("RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY");
        self.finish_commit(&tail.events, tail.force_publish);
        Ok(result)
    }

    fn commit_boundary<T, F>(&self, mutation: F) -> Result<T>
    where
        F: FnOnce(&StatePaths) -> Result<(T, Option<RollupInvalidation>)>,
    {
        let paths = &self.inner.paths;
        let _guard = lock::WorkspaceLock::acquire(&paths.workspace_lock)?;
        let _publish_guard = lock::WorkspaceLock::acquire(&paths.publish_lock)?;
        let (value, rollup) = mutation(paths)?;
        if let Some(rollup) = rollup {
            if matches!(
                rollup,
                RollupInvalidation::Replace | RollupInvalidation::Forget { replaced: true }
            ) {
                snapshot::advance_log_generation(paths)?;
                let legacy = paths.legacy_snapshots_dir();
                if let Err(source) = std::fs::remove_dir_all(&legacy)
                    && source.kind() != io::ErrorKind::NotFound
                {
                    return Err(StoreErr::Io {
                        path: legacy,
                        source,
                    });
                }
            }
            if let Some(path) = paths.latest_snapshot() {
                remove_file_if_exists(&path)?;
            }
            publish::retract_publish_stamp(paths);
            if let Some(path) = paths.rollup_cache() {
                remove_file_if_exists(&path)?;
            }
            if !matches!(rollup, RollupInvalidation::Forget { .. })
                && record::store_maintenance_allowed(&paths.workspace_record)
            {
                snapshot::rebuild(paths)?;
            }
        }
        Ok(value)
    }

    fn commit<T>(&self, f: impl FnOnce(&mut Txn<'_>) -> Result<T>) -> Result<T> {
        let (out, txn) = {
            let _guard = if self.hook_transaction.is_none() {
                Some(lock::WorkspaceLock::acquire(
                    &self.inner.paths.workspace_lock,
                )?)
            } else {
                None
            };
            let mut txn = Txn {
                paths: &self.inner.paths,
                ingress: self.ingress.as_ref(),
                events: Vec::new(),
                force_publish: false,
                staged: self.hook_transaction.is_some(),
                staged_queue: None,
                staged_history: Vec::new(),
            };
            let out = f(&mut txn)?;
            (out, txn)
        };

        if let Some(transaction) = &self.hook_transaction {
            let mut tail = transaction
                .tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tail.events.extend(txn.events);
            tail.force_publish |= txn.force_publish;
            if let Some(queue) = txn.staged_queue {
                tail.queue = Some(queue);
            }
            tail.history.extend(txn.staged_history);
            return Ok(out);
        }

        if !txn.events.is_empty() {
            self.clear_frame_read();
        }
        self.finish_commit(&txn.events, txn.force_publish);
        Ok(out)
    }

    fn finish_commit(&self, events: &[EventEnvelope], force_publish: bool) {
        for event in events {
            self.wake_sidebars_for_event_best_effort(event);
        }
        if force_publish || !events.is_empty() {
            self.publish_tail(force_publish);
            self.reap_dead_sessions_if_due();
        }
    }

    #[must_use = "durability barrier; check the result"]
    pub fn record_workspace(&self, workspace: &ResolvedWorkspace) -> Result<()> {
        self.commit(|txn| write_workspace_record(txn, workspace, None))
    }

    #[cfg(any(test, feature = "testkit"))]
    #[must_use = "durability barrier; check the result"]
    pub fn record_room_bin(
        &self,
        workspace: &ResolvedWorkspace,
        rimz_bin: PathBuf,
        rimz_build: String,
    ) -> Result<()> {
        self.record_room_bin_with_host_ns(
            workspace,
            rimz_bin,
            rimz_build,
            !crate::config::Isolation::process_in_mount_view(),
        )
    }

    #[must_use = "durability barrier; check the result"]
    pub(crate) fn record_room_bin_with_host_ns(
        &self,
        workspace: &ResolvedWorkspace,
        rimz_bin: PathBuf,
        rimz_build: String,
        stamp_host_ns: bool,
    ) -> Result<()> {
        self.commit(|txn| {
            write_workspace_record(
                txn,
                workspace,
                Some((rimz_bin.clone(), rimz_build, stamp_host_ns)),
            )?;
            crate::disk::atomic::link_executable_atomically(&rimz_bin, &txn.paths.room_bin)
                .map_err(record::WorkspaceRecordErr::from)?;
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn set_room_birth_settings(
        &self,
        workspace: &ResolvedWorkspace,
        off: BTreeSet<AgentKind>,
        agent_shell: Option<record::AgentShell>,
    ) -> Result<()> {
        self.commit(|txn| {
            let prior = record::read_optional(&txn.paths.workspace_record)?;
            let mut publish = prior.is_none();
            let mut record =
                rebuild_workspace_record(prior, workspace, WorkspaceIdentity::PreserveSameProject);
            record.remote_control_off = off;
            record.agent_shell = agent_shell;
            if !crate::config::Isolation::process_in_mount_view()
                && let Some(current_ns) = crate::proc::pid_namespace_id()
            {
                publish |= record.host_pid_ns.as_deref() != Some(current_ns);
                record.host_pid_ns = Some(current_ns.to_owned());
            }
            if publish {
                txn.force_publish();
            }
            record::write(txn.paths, &record)?;
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn set_terminal_path(
        &self,
        workspace: &ResolvedWorkspace,
        terminal_path: Option<String>,
    ) -> Result<()> {
        self.commit(|txn| {
            let mut record = load_workspace_record(
                txn.paths,
                workspace,
                WorkspaceIdentity::PreserveSameProject,
            )?;
            record.terminal_path = terminal_path;
            record::write(txn.paths, &record)?;
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn set_skipped_settings(
        &self,
        workspace: &ResolvedWorkspace,
        skipped: Vec<record::SkippedSetting>,
    ) -> Result<()> {
        self.commit(|txn| {
            let mut record = load_workspace_record(
                txn.paths,
                workspace,
                WorkspaceIdentity::PreserveSameProject,
            )?;
            record.skipped = skipped;
            record::write(txn.paths, &record)?;
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn switch_room_login(
        &self,
        workspace: &ResolvedWorkspace,
        kind: &AgentKind,
        name: &crate::ids::LoginName,
    ) -> Result<Option<crate::ids::LoginName>> {
        self.commit(|txn| {
            let mut record = load_workspace_record(
                txn.paths,
                workspace,
                WorkspaceIdentity::PreserveSameProject,
            )?;
            let prior = record.pins.insert(kind.clone(), name.clone());
            record::write(txn.paths, &record)?;
            Ok(prior)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn unpin_room_logins<'a>(
        &self,
        workspace: &ResolvedWorkspace,
        kinds: impl IntoIterator<Item = &'a AgentKind>,
    ) -> Result<crate::ids::RoomLogins> {
        self.commit(|txn| {
            let mut record = load_workspace_record(
                txn.paths,
                workspace,
                WorkspaceIdentity::PreserveSameProject,
            )?;
            let mut removed = crate::ids::RoomLogins::new();
            for kind in kinds {
                if let Some(name) = record.pins.remove(kind) {
                    removed.insert(kind.clone(), name);
                }
            }
            if !removed.is_empty() {
                record::write(txn.paths, &record)?;
            }
            Ok(removed)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub(crate) fn pin_room_logins(
        &self,
        workspace: &ResolvedWorkspace,
        requested: &crate::ids::RoomLogins,
    ) -> Result<()> {
        if requested.is_empty() {
            return Ok(());
        }
        self.commit(|txn| {
            let mut record = load_workspace_record(
                txn.paths,
                workspace,
                WorkspaceIdentity::PreserveSameProject,
            )?;
            for (kind, name) in requested {
                if let Some(current) = record.pins.get(kind)
                    && current != name
                {
                    return Err(StoreErr::RoomLoginsFrozen {
                        kind: kind.clone(),
                        current: current.clone(),
                        requested: name.clone(),
                    });
                }
            }
            if requested
                .iter()
                .all(|(kind, name)| record.pins.get(kind) == Some(name))
            {
                return Ok(());
            }
            record.pins.extend(requested.clone());
            record::write(txn.paths, &record)?;
            Ok(())
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn rewrite_workspace_identity(
        &self,
        workspace: &ResolvedWorkspace,
    ) -> Result<WorkspaceRewriteOutcome> {
        let (messages_rewritten, events_rewritten) = self.commit_boundary(|paths| {
            let mut messages = message::read_queue(&paths.messages_dir)?;
            let messages_rewritten = messages.len();
            for message in &mut messages {
                message.workspace_id = workspace.workspace_id.clone();
            }
            message::write_queue(&paths.messages_dir, &messages)?;
            self.refresh_message_wake(&messages, jiff::Timestamp::now());

            let mut events = event_log::read_all(&paths.events_log)?;
            let events_rewritten = events.len();
            for event in &mut events {
                event.workspace_id = workspace.workspace_id.clone();
            }
            event_log::replace_all(&paths.events_log, &events)?;

            let record = load_workspace_record(paths, workspace, WorkspaceIdentity::Refresh)?;
            record::write(paths, &record)?;
            Ok((
                (messages_rewritten, events_rewritten),
                Some(RollupInvalidation::Replace),
            ))
        })?;

        Ok(WorkspaceRewriteOutcome {
            workspace_id: workspace.workspace_id.clone(),
            messages_rewritten,
            events_rewritten,
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn append_event(&self, event: &EventEnvelope) -> Result<()> {
        self.commit(|txn| txn.append(event))
    }

    #[must_use = "durability barrier; check the result"]
    pub fn tune_agent(
        &self,
        kind: &AgentKind,
        payload: &crate::store::event::AgentTunePayload,
        session_name: &str,
    ) -> Result<bool> {
        self.commit(|txn| {
            let agents = snapshot::catch_up_rollup(txn.paths)?.agents;
            let event = EventEnvelope::agent_tune(
                self.inner.paths.workspace_id.clone(),
                session_name,
                kind,
                payload,
            );
            if payload.setting != crate::agents::state::TuneSetting::Budget {
                let agent = agents
                    .find(kind.as_str(), &payload.agent_id)
                    .ok_or_else(|| StoreErr::AgentTune("session is no longer known".into()))?;
                if agent.ended_at.is_some() {
                    return Err(StoreErr::AgentTune("session has ended".into()));
                }
                if agent.is_provider_subagent() {
                    return Err(StoreErr::AgentTune("session is a provider subagent".into()));
                }
                let changed = agent
                    .tune
                    .clone()
                    .apply(
                        payload.setting,
                        payload.value.as_deref(),
                        event.timestamp,
                        payload.by.as_deref(),
                    )
                    .map_err(|_| {
                        StoreErr::AgentTune(format!("invalid {} value", payload.setting))
                    })?;
                if !changed {
                    return Ok(false);
                }
            }
            txn.append(&event)?;
            Ok(true)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn append_signal(
        &self,
        session_name: &str,
        payload: SignalEventPayload,
    ) -> Result<EventId> {
        let event = EventEnvelope::signal(
            self.inner.paths.workspace_id.clone(),
            session_name,
            &payload,
        );
        let event_id = event.event_id.clone();
        self.commit(|txn| txn.append(&event))?;
        Ok(event_id)
    }

    #[must_use = "durability barrier; check the result"]
    pub fn begin_agent_launch_batch(
        &self,
        requests: &[AgentLaunchRequest],
        scope: AgentLaunchScope,
    ) -> Result<AgentLaunchBatch> {
        self.begin_agent_launch_batch_checked(requests, scope, |_, _| Ok(()))
    }

    #[must_use = "durability barrier; check the result"]
    pub(crate) fn begin_agent_launch_batch_checked(
        &self,
        requests: &[AgentLaunchRequest],
        scope: AgentLaunchScope,
        check: impl FnOnce(&[&AgentState], jiff::Timestamp) -> std::result::Result<(), String>,
    ) -> Result<AgentLaunchBatch> {
        let batch = self.commit(|txn| {
            let base_agents = snapshot::catch_up_rollup(txn.paths)?.agents;
            let launched_at = jiff::Timestamp::now();
            let rows: Vec<&AgentState> = base_agents.iter().collect();
            check(&rows, launched_at).map_err(StoreErr::AgentLaunchIdentity)?;
            let accounts = if requests
                .iter()
                .any(|request| request.login == LaunchLogin::RoomDefault)
            {
                read_room_accounts(txn.paths).map_err(Box::new)?
            } else {
                crate::agents::RoomAccounts::default()
            };
            let identities = allocate_agent_launch_identities(requests, &base_agents, &accounts)?;
            for identity in &identities {
                txn.append(&self.starting_launch_event(identity, &scope, launched_at))?;
            }
            Ok(AgentLaunchBatch { identities, scope })
        })?;
        for identity in &batch.identities {
            if let Err(err) = self.inner.paths.release_handle_dirs(&identity.name) {
                warn!(error = %err, handle = %identity.name, "could not remove an earlier holder's temp and out dirs");
            }
        }
        Ok(batch)
    }

    #[must_use = "durability barrier; check the result"]
    pub fn begin_agent_swap(
        &self,
        source: &AgentState,
        request: &AgentLaunchRequest,
        scope: AgentLaunchScope,
    ) -> Result<AgentLaunchBatch> {
        self.begin_agent_swap_with(source, request, scope, jiff::Timestamp::now)
    }

    fn begin_agent_swap_with(
        &self,
        source: &AgentState,
        request: &AgentLaunchRequest,
        scope: AgentLaunchScope,
        clock: impl FnOnce() -> jiff::Timestamp,
    ) -> Result<AgentLaunchBatch> {
        self.commit(|txn| {
            let base_agents = snapshot::catch_up_rollup(txn.paths)?.agents;
            let now = clock();
            let abandoned = abandoned_swaps(&base_agents, source, now);
            for row in &abandoned {
                txn.append(&self.failed_launch_event(
                    &reservation_identity(row),
                    &scope.session_name,
                    &scope.cwd,
                    None,
                ))?;
            }
            let base_agents = if abandoned.is_empty() {
                base_agents
            } else {
                snapshot::catch_up_rollup(txn.paths)?.agents
            };
            let identity = swap_identity(&base_agents, source, request, || {
                read_room_accounts(txn.paths)
            })?;
            txn.append(&self.starting_launch_event(&identity, &scope, now))?;
            Ok(AgentLaunchBatch {
                identities: vec![identity],
                scope,
            })
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn abort_agent_swap(
        &self,
        identity: &AgentLaunchIdentity,
        scope: &AgentLaunchScope,
    ) -> Result<SwapAbort> {
        self.commit(|txn| {
            let agents = snapshot::catch_up_rollup(txn.paths)?.agents;
            let epoch = identity.launch.epoch.unwrap_or(0);
            if crate::agents::state::epoch_stood(agents.iter(), identity.launch_id(), epoch) {
                return Ok(SwapAbort::Bound);
            }
            txn.append(&self.failed_launch_event(
                identity,
                &scope.session_name,
                &scope.cwd,
                scope.branch.as_deref(),
            ))?;
            let cancelled = has_ended_reservation(&agents, identity.launch_id(), epoch);
            Ok(if swap_source_ended(agents.iter(), identity) {
                SwapAbort::Ended
            } else if cancelled {
                SwapAbort::Cancelled
            } else {
                SwapAbort::Aborted
            })
        })
    }

    pub fn swap_source_ended(&self, identity: &AgentLaunchIdentity) -> Result<bool> {
        Ok(swap_source_ended(self.audit_rows()?.iter(), identity))
    }

    #[must_use = "durability barrier; check the result"]
    pub fn fail_agent_launch_batch(&self, batch: &AgentLaunchBatch) -> Result<()> {
        self.fail_agent_launch_batch_with(batch, Store::fail_agent_launch_in_scope)
    }

    fn fail_agent_launch_batch_with(
        &self,
        batch: &AgentLaunchBatch,
        mut fail: impl FnMut(&Store, &AgentLaunchIdentity, &AgentLaunchScope) -> Result<()>,
    ) -> Result<()> {
        for identity in &batch.identities {
            fail(self, identity, &batch.scope)?;
        }
        Ok(())
    }

    fn fail_agent_launch_in_scope(
        &self,
        identity: &AgentLaunchIdentity,
        scope: &AgentLaunchScope,
    ) -> Result<()> {
        self.commit(|txn| {
            txn.append(&self.failed_launch_event(
                identity,
                &scope.session_name,
                &scope.cwd,
                scope.branch.as_deref(),
            ))
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn cancel_unbound_swap(
        &self,
        reservation: &AgentState,
        session_name: &str,
        cwd: &Path,
    ) -> Result<bool> {
        self.cancel_unbound_launch(
            &reservation.kind,
            &reservation.agent_id,
            session_name,
            cwd,
            is_open_swap,
        )
    }

    #[must_use = "durability barrier; check the result"]
    pub fn cancel_unbound_agent_launch(
        &self,
        kind: &crate::ids::AgentKind,
        launch_id: &AgentSessionId,
        session_name: &str,
        cwd: &Path,
    ) -> Result<bool> {
        self.cancel_unbound_launch(kind, launch_id, session_name, cwd, |_| true)
    }

    fn cancel_unbound_launch(
        &self,
        kind: &crate::ids::AgentKind,
        launch_id: &AgentSessionId,
        session_name: &str,
        cwd: &Path,
        eligible: impl Fn(&AgentState) -> bool,
    ) -> Result<bool> {
        self.commit(|txn| {
            let agents = snapshot::catch_up_rollup(txn.paths)?.agents;
            let Some(agent) = agents.iter().find(|agent| {
                agent.kind == *kind
                    && agent.agent_id == *launch_id
                    && agent.agent_id.is_provisional()
                    && agent.runtime_owner.is_none()
                    && eligible(agent)
            }) else {
                return Ok(false);
            };
            if agent.status == crate::agents::AgentStatus::Failed {
                return Ok(true);
            }
            txn.append(&self.failed_launch_event(
                &reservation_identity(agent),
                session_name,
                cwd,
                None,
            ))?;
            Ok(true)
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn bind_agent_launch(
        &self,
        identity: &AgentLaunchIdentity,
        session_name: &str,
        cwd: &Path,
        pane_id: &crate::ids::PaneId,
        system_prompt_digest: Option<&str>,
    ) -> Result<()> {
        self.commit(|txn| {
            if identity.launch.epoch.is_some_and(|epoch| epoch > 0) {
                let agents = snapshot::catch_up_rollup(txn.paths)?.agents;
                if agents.iter().any(|agent| {
                    agent.kind == identity.kind
                        && agent.agent_id == identity.agent_id
                        && agent.agent_id.is_provisional()
                        && agent.session_over()
                }) {
                    return Err(StoreErr::AgentLaunchIdentity(SWAP_NEVER_BOUND.into()));
                }
            }
            txn.append(&self.agent_launch_event(
                identity,
                AgentLaunchState::Bound,
                session_name,
                cwd,
                |payload| {
                    payload.pane_id = Some(pane_id.clone());
                    payload.runtime_owner = Some(runtime::current_process_owner(
                        RuntimeOwnerKind::Agent,
                        identity.agent_id.as_str(),
                    ));
                    payload.system_prompt_digest = system_prompt_digest.map(ToOwned::to_owned);
                },
            ))
        })
    }

    #[must_use = "durability barrier; check the result"]
    #[allow(clippy::too_many_arguments)]
    pub fn attach_agent_pane(
        &self,
        kind: &crate::ids::AgentKind,
        agent_id: &crate::ids::AgentSessionId,
        launch_id: Option<&crate::ids::AgentSessionId>,
        login: &crate::ids::LoginName,
        session_name: &str,
        pane_id: &crate::ids::PaneId,
        runtime_owner: RuntimeOwner,
        isolation: Option<crate::config::Isolation>,
        effective_isolation: Option<crate::config::Isolation>,
        launch: Option<&LaunchParams>,
    ) -> Result<()> {
        self.commit(|txn| {
            let agents = snapshot::catch_up_rollup(txn.paths)?.agents;
            if let Some((launch_id, epoch)) = launch_id
                .zip(launch.and_then(|launch| launch.epoch))
                .filter(|(_, epoch)| *epoch > 0)
                && !crate::agents::state::epoch_stood(agents.iter(), launch_id, epoch)
                && has_ended_reservation(&agents, launch_id, epoch)
            {
                return Err(StoreErr::AgentLaunchIdentity(SWAP_NEVER_BOUND.into()));
            }
            let pane = PaneRef {
                pane_pid: Some(std::process::id()),
                ..PaneRef::from_id(pane_id.clone())
            };
            let superseded = lifecycle::superseded_on_attach(
                &self.inner.paths.workspace_id,
                session_name,
                kind,
                agent_id,
                &pane,
                &runtime_owner,
                &agents,
            );
            let attached = EventEnvelope::agent_attached(
                self.inner.paths.workspace_id.clone(),
                session_name,
                kind,
                AgentAttachPayload {
                    record: launch.and_then(|launch| launch.record.as_deref().cloned()),
                    tier: launch.and_then(|launch| launch.tier.as_deref().cloned()),
                    middleware: launch.and_then(|launch| launch.middleware.as_deref().cloned()),
                    labels: launch
                        .map(|launch| launch.labels.clone())
                        .unwrap_or_default(),
                    mode: launch.and_then(|launch| launch.mode),
                    agent_id: agent_id.clone(),
                    isolation,
                    effective_isolation,
                    launch_id: launch_id.cloned(),
                    epoch: launch.and_then(|launch| launch.epoch),
                    login: Some(login.clone()),
                    pane_id: pane.pane_id,
                    pane_pid: pane.pane_pid,
                    runtime_owner,
                },
            );
            txn.append_batch(&[attached].into_iter().chain(superseded).collect::<Vec<_>>())
        })?;
        if let Err(err) =
            pending_recovery::attach(&self.inner.paths, &(kind.clone(), agent_id.clone()))
        {
            warn!(error = %err, %agent_id, "could not take the attached agent out of pending recovery");
        }
        Ok(())
    }

    #[must_use = "durability barrier; check the result"]
    pub fn record_launch_warnings(
        &self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        launch_id: Option<&AgentSessionId>,
        session_name: &str,
        warnings: Vec<String>,
    ) -> Result<()> {
        self.commit(|txn| {
            txn.append(&EventEnvelope::agent_launch_warnings(
                self.inner.paths.workspace_id.clone(),
                session_name,
                kind,
                AgentLaunchWarningsPayload {
                    agent_id: agent_id.clone(),
                    launch_id: launch_id.cloned(),
                    warnings,
                },
            ))
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn fail_agent_launch(
        &self,
        identity: &AgentLaunchIdentity,
        session_name: &str,
        cwd: &Path,
    ) -> Result<()> {
        self.commit(|txn| txn.append(&self.failed_launch_event(identity, session_name, cwd, None)))
    }

    fn starting_launch_event(
        &self,
        identity: &AgentLaunchIdentity,
        scope: &AgentLaunchScope,
        at: jiff::Timestamp,
    ) -> EventEnvelope {
        let mut event = self.agent_launch_event(
            identity,
            AgentLaunchState::Starting,
            &scope.session_name,
            &scope.cwd,
            |payload| {
                payload.worktree_branch = scope.branch.clone();
                payload.description = scope
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|description| !description.is_empty())
                    .map(ToOwned::to_owned);
            },
        );
        event.timestamp = at;
        event
    }

    fn failed_launch_event(
        &self,
        identity: &AgentLaunchIdentity,
        session_name: &str,
        cwd: &Path,
        branch: Option<&str>,
    ) -> EventEnvelope {
        self.agent_launch_event(
            identity,
            AgentLaunchState::Failed,
            session_name,
            cwd,
            |payload| payload.worktree_branch = branch.map(ToOwned::to_owned),
        )
    }

    fn agent_launch_event(
        &self,
        identity: &AgentLaunchIdentity,
        state: AgentLaunchState,
        session_name: &str,
        cwd: &Path,
        fill: impl FnOnce(&mut AgentLaunchPayload),
    ) -> EventEnvelope {
        let mut payload = AgentLaunchPayload {
            system_prompt_digest: None,
            agent_id: identity.agent_id.clone(),
            launch_id: Some(identity.launch_id().clone()),
            agent_name: identity.name.clone(),
            agent_name_explicit: identity.name_explicit,
            launch: identity.launch.clone(),
            state,
            run_id: identity.run_id.clone(),
            pane_id: None,
            runtime_owner: None,
            worktree_path: Some(cwd.to_string_lossy().into_owned()),
            worktree_branch: None,
            prompt: identity
                .prompt
                .as_deref()
                .filter(|prompt| !prompt.trim().is_empty())
                .map(ToOwned::to_owned),
            description: None,
        };
        fill(&mut payload);
        EventEnvelope::agent_launched(
            self.inner.paths.workspace_id.clone(),
            session_name,
            &identity.kind,
            payload,
        )
    }

    #[must_use = "durability barrier; check the result"]
    pub fn rotate_event_log(
        &self,
        min_bytes: u64,
        archive_older_than: Option<Duration>,
    ) -> Result<EventLogRotationOutcome> {
        self.rotate_event_log_with(min_bytes, archive_older_than, event_log::rotate)
    }

    fn rotate_event_log_with<F>(
        &self,
        min_bytes: u64,
        archive_older_than: Option<Duration>,
        rotate: F,
    ) -> Result<EventLogRotationOutcome>
    where
        F: FnOnce(&Path, &Path, u64) -> event_log::Result<event_log::RotationOutcome>,
    {
        if !record::store_maintenance_allowed(&self.inner.paths.workspace_record) {
            let current_bytes = std::fs::metadata(&self.inner.paths.events_log)
                .map(|meta| meta.len())
                .unwrap_or(0);
            return Ok(EventLogRotationOutcome {
                rotation: event_log::RotationOutcome::Skipped { current_bytes },
                pruned: event_log::PruneOutcome::default(),
                carryover_agents: 0,
            });
        }
        let (rotation, carryover_agents) = self.commit_boundary(|paths| {
            let carryover_agents = snapshot::stage_carryover_for_rotation(paths, min_bytes)?;

            let rotation = rotate(&paths.events_log, &paths.events_archive_dir, min_bytes)?;
            let rollup = rotation.is_rotated().then_some(RollupInvalidation::Replace);
            Ok(((rotation, carryover_agents), rollup))
        })?;
        let _guard = lock::WorkspaceLock::acquire(&self.inner.paths.workspace_lock)?;
        let pruned = if let Some(older_than) = archive_older_than {
            event_log::prune_archive(&self.inner.paths.events_archive_dir, older_than)?
        } else {
            event_log::PruneOutcome::default()
        };
        Ok(EventLogRotationOutcome {
            rotation,
            pruned,
            carryover_agents,
        })
    }

    #[must_use = "durability barrier; check the result"]
    pub fn prune_carryover(&self, older_than: Duration) -> Result<usize> {
        if !record::store_maintenance_allowed(&self.inner.paths.workspace_record) {
            return Ok(0);
        }
        let removed = {
            let _guard = lock::WorkspaceLock::acquire(&self.inner.paths.workspace_lock)?;
            let _publish_guard = lock::WorkspaceLock::acquire(&self.inner.paths.publish_lock)?;
            let removed = snapshot::prune_carryover(&self.inner.paths, older_than)?;
            if removed > 0 {
                snapshot::rebuild(&self.inner.paths)?;
            }
            removed
        };
        Ok(removed)
    }

    #[must_use = "durability barrier; check the result"]
    pub fn repair_event_log(&self) -> Result<event_log::RepairOutcome> {
        self.commit_boundary(|paths| {
            let outcome = event_log::repair(&paths.events_log)?;
            let rollup = outcome.truncated().then_some(RollupInvalidation::Drop);
            Ok((outcome, rollup))
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceIdentity {
    Refresh,
    PreserveSameProjectWorktree,
    PreserveSameProject,
}

fn write_workspace_record(
    txn: &mut Txn<'_>,
    workspace: &ResolvedWorkspace,
    rimz_target: Option<(PathBuf, String, bool)>,
) -> Result<()> {
    let prior = record::read_optional(&txn.paths.workspace_record)?;
    let mut publish = prior.as_ref().is_none_or(|prior| {
        prior.project_root != workspace.project_root
            || prior.session_name != workspace.session_name
            || prior.root_class != workspace.root_class
    });
    let identity = if rimz_target.is_some() {
        WorkspaceIdentity::Refresh
    } else {
        WorkspaceIdentity::PreserveSameProjectWorktree
    };
    let mut record = rebuild_workspace_record(prior, workspace, identity);
    if let Some((rimz_bin, rimz_build, stamp_host_ns)) = rimz_target {
        record.rimz_bin = Some(rimz_bin);
        record.rimz_build = Some(rimz_build);
        if stamp_host_ns && !crate::config::Isolation::process_in_mount_view() {
            let next_ns = crate::proc::pid_namespace_id().map(ToOwned::to_owned);
            publish |= next_ns.is_some() && record.host_pid_ns != next_ns;
            record.host_pid_ns = next_ns;
        }
    }
    if publish {
        txn.force_publish();
    }
    record::write(txn.paths, &record)?;
    Ok(())
}

fn load_workspace_record(
    paths: &StatePaths,
    workspace: &ResolvedWorkspace,
    identity: WorkspaceIdentity,
) -> Result<record::WorkspaceRecord> {
    Ok(rebuild_workspace_record(
        record::read_optional(&paths.workspace_record)?,
        workspace,
        identity,
    ))
}

fn rebuild_workspace_record(
    prior: Option<record::WorkspaceRecord>,
    workspace: &ResolvedWorkspace,
    identity: WorkspaceIdentity,
) -> record::WorkspaceRecord {
    let mut record = record::WorkspaceRecord::from_resolved(workspace);
    if let Some(prior) = prior {
        if prior.project_root == workspace.project_root {
            match identity {
                WorkspaceIdentity::Refresh => {}
                WorkspaceIdentity::PreserveSameProjectWorktree => {
                    record.worktree_root = prior.worktree_root;
                }
                WorkspaceIdentity::PreserveSameProject => {
                    record.workspace_id = prior.workspace_id;
                    record.project_root = prior.project_root;
                    record.worktree_root = prior.worktree_root;
                    record.session_name = prior.session_name;
                    record.root_class = prior.root_class;
                }
            }
        }
        record.rimz_bin = prior.rimz_bin;
        record.rimz_build = prior.rimz_build;
        record.host_pid_ns = prior.host_pid_ns;
        record.pins = prior.pins;
        record.skipped = prior.skipped;
        record.agent_shell = prior.agent_shell;
        record.terminal_path = prior.terminal_path;
        record.remote_control_off = prior.remote_control_off;
    }
    record
}

fn allocate_agent_launch_identities(
    requests: &[AgentLaunchRequest],
    agents: &snapshot::AgentRollup,
    accounts: &crate::agents::RoomAccounts,
) -> Result<Vec<AgentLaunchIdentity>> {
    let mut taken: BTreeSet<String> = agents
        .iter()
        .filter_map(|agent| agent.name.clone())
        .collect();
    let session_ids = agents
        .iter()
        .map(|agent| agent.agent_id.as_str())
        .collect::<Vec<_>>();
    let mut identities = Vec::with_capacity(requests.len());
    for request in requests {
        let name_explicit = matches!(&request.name, AgentLaunchName::Explicit(_));
        let name = match &request.name {
            AgentLaunchName::Explicit(name) => {
                validate_agent_launch_name(name)?;
                if name_taken(name, &taken, &session_ids) {
                    return Err(StoreErr::AgentLaunchIdentity(format!(
                        "agent name `{name}` is already in use"
                    )));
                }
                name.clone()
            }
            AgentLaunchName::Soft(name)
                if crate::agents::petname::valid_agent_name(name)
                    && !name_taken(name, &taken, &session_ids) =>
            {
                name.clone()
            }
            AgentLaunchName::Soft(_) | AgentLaunchName::Mint => {
                mint_available_agent_name(&taken, &session_ids)
            }
        };
        taken.insert(name.clone());
        let login = resolve_launch_login(request, || accounts.name(&request.kind))?;
        let mut launch = request.launch.clone();
        launch.login = login;
        identities.push(AgentLaunchIdentity {
            kind: request.kind.clone(),
            agent_id: request.agent_id.clone(),
            name,
            name_explicit,
            launch,
            launch_id: None,
            run_id: request.run_id.clone(),
            prompt: request.prompt.clone(),
        });
    }
    Ok(identities)
}

fn swap_source_ended<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    identity: &AgentLaunchIdentity,
) -> bool {
    let epoch = identity.launch.epoch.unwrap_or(0);
    crate::agents::state::launch_members(agents, &identity.kind, identity.launch_id())
        .into_iter()
        .filter(|member| member.epoch != epoch)
        .all(AgentState::session_over)
}

fn read_room_accounts(
    paths: &StatePaths,
) -> std::result::Result<crate::agents::RoomAccounts, crate::agents::RoomLoginErr> {
    crate::agents::room_accounts(
        &paths.workspace_record,
        None,
        &crate::config::MachineConfig::load_lenient(),
    )
}

fn resolve_launch_login(
    request: &AgentLaunchRequest,
    room_default: impl FnOnce()
        -> std::result::Result<crate::ids::LoginName, crate::agents::RoomLoginErr>,
) -> Result<Option<crate::ids::LoginName>> {
    let login = match &request.login {
        LaunchLogin::RoomDefault => room_default().map_err(Box::new)?,
        LaunchLogin::Pinned(name) => name.clone(),
    };
    Ok((!login.is_default()).then_some(login))
}

fn has_ended_reservation(
    agents: &snapshot::AgentRollup,
    launch_id: &AgentSessionId,
    epoch: u32,
) -> bool {
    agents.iter().any(|row| {
        row.launch_key() == launch_id
            && row.epoch == epoch
            && row.agent_id.is_provisional()
            && row.session_over()
    })
}

fn swap_identity(
    agents: &snapshot::AgentRollup,
    source: &AgentState,
    request: &AgentLaunchRequest,
    accounts: impl FnOnce() -> std::result::Result<
        crate::agents::RoomAccounts,
        crate::agents::RoomLoginErr,
    >,
) -> Result<AgentLaunchIdentity> {
    let handle = source
        .name
        .clone()
        .unwrap_or_else(|| source.agent_id.to_string());
    let launch = source.launch_key();
    let members = crate::agents::state::launch_members(agents.iter(), &source.kind, launch);
    let holds = crate::agents::state::launch_holder(&members)
        .into_iter()
        .any(|row| {
            row.kind == source.kind && row.agent_id == source.agent_id && !row.session_over()
        });
    if !holds {
        return Err(StoreErr::SwapNotHolder { agent: handle });
    }
    if members.iter().any(|row| is_open_swap(row)) {
        return Err(StoreErr::SwapInFlight { agent: handle });
    }
    let epoch = members
        .iter()
        .map(|row| row.epoch)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| StoreErr::SwapEpochOverflow {
            agent: handle.clone(),
        })?;
    let login = resolve_launch_login(request, || accounts()?.name(&request.kind))?;
    let mut params = request.launch.clone();
    params.login = login;
    params.epoch = Some(epoch);
    Ok(AgentLaunchIdentity {
        kind: request.kind.clone(),
        agent_id: request.agent_id.clone(),
        launch_id: Some(launch.clone()),
        name: handle,
        name_explicit: source.name_explicit,
        launch: params,
        run_id: request.run_id.clone(),
        prompt: request.prompt.clone(),
    })
}

fn is_open_swap(row: &AgentState) -> bool {
    row.agent_id.is_provisional() && row.epoch > 0 && !row.launch_bound && !row.session_over()
}

fn abandoned_swaps(
    agents: &snapshot::AgentRollup,
    source: &AgentState,
    now: jiff::Timestamp,
) -> Vec<AgentState> {
    let open_for = jiff::SignedDuration::try_from(SWAP_RESERVATION_OPEN).unwrap_or_default();
    crate::agents::state::launch_members(agents.iter(), &source.kind, source.launch_key())
        .into_iter()
        .filter(|row| {
            is_open_swap(row)
                && row
                    .last_seen
                    .saturating_add(open_for)
                    .is_ok_and(|expires| expires <= now)
        })
        .cloned()
        .collect()
}

fn reservation_identity(row: &AgentState) -> AgentLaunchIdentity {
    AgentLaunchIdentity {
        kind: row.kind.clone(),
        agent_id: row.agent_id.clone(),
        launch_id: row.launch_id.clone(),
        name: row.name.clone().unwrap_or_else(|| row.agent_id.to_string()),
        name_explicit: row.name_explicit,
        launch: LaunchParams {
            epoch: Some(row.epoch),
            ..Default::default()
        },
        run_id: None,
        prompt: None,
    }
}

fn validate_agent_launch_name(name: &str) -> Result<()> {
    if crate::agents::petname::valid_agent_name(name) {
        Ok(())
    } else {
        Err(StoreErr::AgentLaunchIdentity(format!(
            "invalid agent name `{name}`; use ASCII letters, numbers, and `-`"
        )))
    }
}

fn name_taken(name: &str, taken: &BTreeSet<String>, session_ids: &[&str]) -> bool {
    taken.contains(name) || session_ids.iter().any(|session| session.starts_with(name))
}

fn mint_available_agent_name(taken: &BTreeSet<String>, session_ids: &[&str]) -> String {
    loop {
        let candidate = crate::agents::petname::mint(|name| taken.contains(name));
        if crate::agents::petname::valid_agent_name(&candidate)
            && !name_taken(&candidate, taken, session_ids)
        {
            return candidate;
        }
    }
}

#[cfg(test)]
mod tests;
