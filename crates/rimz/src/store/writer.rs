//! Store mutation vocabulary and write path: every mutation's lock →
//! event-append critical section, and the off-lock wakeup + publish tail that
//! follows a commit. Public intent and outcome types are consumed outside the
//! store; implementation submodules stay private. The read side (snapshots,
//! projections) stays in `mod.rs`.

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
    EventEnvelope, SIGNAL_METHOD, SignalEventPayload,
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

/// Terminal audit-only message outcome for a target that never resolved to a
/// durable receiver card.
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
    /// Resolve the room default under the launch batch's workspace lock.
    RoomDefault,
    /// Preserve a session's or launching parent's exact account, or one launch's
    /// explicit account.
    Pinned(crate::ids::LoginName),
}

impl From<Option<crate::ids::LoginName>> for LaunchLogin {
    /// A named pin, or the room default when nothing is pinned.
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
    /// The row key this wrapper tracks and binds: a provisional launch or swap
    /// reservation key (also failed under this key if startup aborts), or the
    /// resumed session's own id when resuming without a reservation.
    pub agent_id: AgentSessionId,
    /// The agent's stable launch id when it differs from the row key: a swap
    /// keeps its agent's launch id under a fresh provisional key, and a
    /// reservationless resume carries the launch id beside its session key.
    /// Absent when the row key is the launch id.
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
    /// The agent's stable launch id: the row key unless another is carried.
    pub fn launch_id(&self) -> &AgentSessionId {
        self.launch_id.as_ref().unwrap_or(&self.agent_id)
    }
}

const SWAP_NEVER_BOUND: &str = "this restart or molt was cancelled or failed before its replacement bound; the agent stays in its old session; do not retry this command";

/// How long a swap's coordinator waits for its replacement to bind before it
/// aborts the swap. The wrapper binds before its provider starts: about 50 ms
/// on host and 70 ms under scoped isolation in a sandbox room, so this leaves
/// room for a cold binary and a loaded host.
pub const SWAP_BIND_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// How long an unstood swap reservation counts as starting: the routine's
/// longest wait (placement plus [`SWAP_BIND_WAIT`]) with margin. Past it the
/// coordinator is gone, and the next swap fails the reservation.
pub(crate) const SWAP_RESERVATION_OPEN: std::time::Duration =
    crate::agents::AgentState::LAUNCH_RESERVATION_OPEN;

/// What [`Store::abort_agent_swap`] found under the workspace lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapAbort {
    /// The reservation had not stood and is now failed; the replaced session
    /// still holds the agent.
    Aborted,
    /// The reservation had not stood and is now failed, and no other session
    /// of the agent's launch is live: a stop ended the agent meanwhile.
    Ended,
    /// Another writer had failed the reservation first, a stop or its own
    /// wrapper, and the replaced session still holds the agent: a stop that
    /// cancelled it may still be ending that session.
    Cancelled,
    /// The reservation's row has stood, so it holds the agent and the abort
    /// wrote nothing.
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
}

impl Txn<'_> {
    fn append(&mut self, event: &EventEnvelope) -> Result<()> {
        let mut event = event.clone();
        if let Some((ingress, at)) = self.ingress {
            event.ingress = Some(ingress.clone());
            event.timestamp = *at;
        }
        if !self.staged {
            event_log::append(&self.paths.events_log, &event)?;
        }
        self.events.push(event);
        Ok(())
    }

    fn append_batch(&mut self, events: &[EventEnvelope]) -> Result<()> {
        let mut events = events.to_vec();
        if let Some((ingress, at)) = self.ingress {
            for event in &mut events {
                event.ingress = Some(ingress.clone());
                event.timestamp = *at;
            }
        }
        if !self.staged {
            event_log::append_batch(&self.paths.events_log, &events)?;
        }
        self.events.extend(events);
        Ok(())
    }

    fn force_publish(&mut self) {
        self.force_publish = true;
    }
}

#[derive(Debug)]
pub(super) struct HookTransaction {
    _lock: lock::WorkspaceLock,
    pub(super) tail: std::sync::Mutex<(Vec<EventEnvelope>, bool)>,
}

enum RollupInvalidation {
    /// Log replaced: advance the durable generation and rebuild.
    Replace,
    /// Log cut in place: drop the rollup and rebuild.
    Drop,
    /// History forgotten: drop the rollup and publish nothing.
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

    /// Attribute all events written through this handle to one ingress frame.
    pub fn for_hook_ingress(&self, ingress: EventId, at: jiff::Timestamp) -> Self {
        Self {
            ingress: Some((ingress, at)),
            frame_read: Some(std::sync::Arc::default()),
            ..self.clone()
        }
    }

    /// Stage the lifecycle batch under one lock and publish one ordered append before release.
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
            tail: std::sync::Mutex::new((Vec::new(), false)),
        });
        let scoped = Self {
            hook_transaction: Some(transaction.clone()),
            ..self.clone()
        };
        let result = apply(&scoped)?;
        drop(scoped);
        let (events, force) = transaction
            .tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        event_log::append_batch(&self.paths().events_log, &events).map_err(StoreErr::from)?;
        // Release the held fold base before the append's publish catches up.
        if !events.is_empty() {
            self.clear_frame_read();
        }
        drop(transaction);
        #[cfg(feature = "testkit")]
        crate::testkit::process_rendezvous("RIMZ_TEST_HOOK_DRAIN_AFTER_LOCKED_APPLY");
        for event in &events {
            self.wake_sidebars_for_event_best_effort(event);
        }
        if force || !events.is_empty() {
            self.publish_tail(force);
            self.reap_dead_sessions_if_due();
        }
        Ok(result)
    }

    /// Run a mutation that may replace or cut the active event log.
    ///
    /// The publish lock fences checkpoint writers under the canonical
    /// workspace → publish lock order. When the log changed, retract the
    /// published view before touching the rollup cache so a crash leaves
    /// readers folding for themselves, never trusting an offset that can alias
    /// into the fresh log after it regrows. Log replacements also retract the
    /// legacy state checkpoint. Forget drops without rebuilding.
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
            };
            let out = f(&mut txn)?;
            (out, txn)
        };

        if let Some(transaction) = &self.hook_transaction {
            let mut tail = transaction
                .tail
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            tail.0.extend(txn.events);
            tail.1 |= txn.force_publish;
            return Ok(out);
        }

        if !txn.events.is_empty() {
            self.clear_frame_read();
        }
        for event in &txn.events {
            self.wake_sidebars_for_event_best_effort(event);
        }
        if txn.force_publish || !txn.events.is_empty() {
            self.publish_tail(txn.force_publish);
            self.reap_dead_sessions_if_due();
        }
        Ok(out)
    }

    /// Persist the project-root index used by maintenance commands. This does
    /// not change agent state or wake sidebars, and republishes the snapshot
    /// when identity-visible record fields change.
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

    /// Replace settings chosen for a new session before any pane can launch.
    #[must_use = "durability barrier; check the result"]
    pub fn set_room_birth_settings(
        &self,
        workspace: &ResolvedWorkspace,
        off: BTreeSet<AgentKind>,
        agent_shell: Option<record::AgentShell>,
    ) -> Result<()> {
        self.commit(|txn| {
            let prior = record::read_optional(&txn.paths.workspace_record)?;
            let mut record =
                workspace_record_preserving_room_state(prior.as_ref(), workspace, None);
            record.remote_control_off = off;
            record.agent_shell = agent_shell;
            if !crate::config::Isolation::process_in_mount_view()
                && let Some(current_ns) = crate::proc::pid_namespace_id()
            {
                record.host_pid_ns = Some(current_ns.to_owned());
            }
            if prior.as_ref().is_none_or(|prior| {
                record.host_pid_ns.is_some() && prior.host_pid_ns != record.host_pid_ns
            }) {
                txn.force_publish();
            }
            record::write(txn.paths, &record)?;
            Ok(())
        })
    }

    /// Save the `PATH` of the terminal entering the room, `None` when it had none.
    #[must_use = "durability barrier; check the result"]
    pub fn set_terminal_path(
        &self,
        workspace: &ResolvedWorkspace,
        terminal_path: Option<String>,
    ) -> Result<()> {
        self.commit(|txn| {
            let prior = record::read_optional(&txn.paths.workspace_record)?;
            let mut record =
                workspace_record_preserving_room_state(prior.as_ref(), workspace, None);
            record.terminal_path = terminal_path;
            record::write(txn.paths, &record)?;
            Ok(())
        })
    }

    /// Replace the warnings from the room's latest configuration judgment.
    #[must_use = "durability barrier; check the result"]
    pub fn set_skipped_settings(
        &self,
        workspace: &ResolvedWorkspace,
        skipped: Vec<record::SkippedSetting>,
    ) -> Result<()> {
        self.commit(|txn| {
            let prior = record::read_optional(&txn.paths.workspace_record)?;
            let mut record =
                workspace_record_preserving_room_state(prior.as_ref(), workspace, None);
            record.skipped = skipped;
            record::write(txn.paths, &record)?;
            Ok(())
        })
    }

    /// Pin one provider's future launches without changing existing agent stamps.
    #[must_use = "durability barrier; check the result"]
    pub fn switch_room_login(
        &self,
        workspace: &ResolvedWorkspace,
        kind: &AgentKind,
        name: &crate::ids::LoginName,
    ) -> Result<Option<crate::ids::LoginName>> {
        self.commit(|txn| {
            let prior = record::read_optional(&txn.paths.workspace_record)?;
            let mut record =
                workspace_record_preserving_room_state(prior.as_ref(), workspace, None);
            let prior = record.pins.insert(kind.clone(), name.clone());
            record::write(txn.paths, &record)?;
            Ok(prior)
        })
    }

    /// Follow live defaults for the given providers; absent pins do not rewrite the record.
    #[must_use = "durability barrier; check the result"]
    pub fn unpin_room_logins<'a>(
        &self,
        workspace: &ResolvedWorkspace,
        kinds: impl IntoIterator<Item = &'a AgentKind>,
    ) -> Result<crate::ids::RoomLogins> {
        self.commit(|txn| {
            let prior = record::read_optional(&txn.paths.workspace_record)?;
            let mut record =
                workspace_record_preserving_room_state(prior.as_ref(), workspace, None);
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
            let prior = record::read_optional(&txn.paths.workspace_record)?;
            let mut record =
                workspace_record_preserving_room_state(prior.as_ref(), workspace, None);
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

    /// Rewrite durable workspace identity after a project root move.
    ///
    /// The caller has already moved the state directory to the new
    /// `<workspace_id>` path. This method updates event envelopes, the
    /// workspace metadata record, and the rebuilt snapshot under one workspace
    /// lock.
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

            let prior = record::read_optional(&paths.workspace_record)?;
            let record = workspace_record_preserving_room_state(prior.as_ref(), workspace, None);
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

    /// Append a freestanding event.
    #[must_use = "durability barrier; check the result"]
    pub fn append_event(&self, event: &EventEnvelope) -> Result<()> {
        self.commit(|txn| txn.append(event))
    }

    /// Commit a session override and its audit record, refusing ineligible live settings.
    #[must_use = "durability barrier; check the result"]
    pub fn tune_agent(
        &self,
        kind: &AgentKind,
        payload: &crate::store::event::AgentTunePayload,
        session_name: &str,
    ) -> Result<bool> {
        self.commit(|txn| {
            let (_, agents, _) = snapshot::catch_up_rollup(txn.paths)?;
            let event = EventEnvelope::new(
                self.inner.paths.workspace_id.clone(),
                session_name,
                kind.as_str(),
                "agent",
                "agent.tune",
                serde_json::to_value(payload).expect("tune payload contains only JSON fields"),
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
        let event = EventEnvelope::new(
            self.inner.paths.workspace_id.clone(),
            session_name,
            "rimz",
            "signal",
            SIGNAL_METHOD,
            serde_json::to_value(payload).expect("signal payload is JSON-serializable"),
        );
        let event_id = event.event_id.clone();
        self.commit(|txn| txn.append(&event))?;
        Ok(event_id)
    }

    /// Allocate final agent card identities from the durable agent fold and
    /// append their launch events under the same workspace lock.
    #[must_use = "durability barrier; check the result"]
    pub fn begin_agent_launch_batch(
        &self,
        requests: &[AgentLaunchRequest],
        scope: AgentLaunchScope,
    ) -> Result<AgentLaunchBatch> {
        self.reserve_agent_launch_batch(requests, scope, |_, _| Ok(()))
    }

    #[must_use = "durability barrier; check the result"]
    pub(crate) fn begin_agent_launch_batch_checked(
        &self,
        requests: &[AgentLaunchRequest],
        scope: AgentLaunchScope,
        check: impl FnOnce(&[&AgentState], jiff::Timestamp) -> std::result::Result<(), String>,
    ) -> Result<AgentLaunchBatch> {
        self.reserve_agent_launch_batch(requests, scope, check)
    }

    /// Reserve a RimZ swap of `source`'s agent: one Starting launch event
    /// under a fresh provisional key (`request.agent_id`) that keeps the
    /// agent's launch id and handle at one epoch past the highest on its
    /// launch, failed reservations included. Refused under the lock unless
    /// `source` is a live holder row and the launch has no reservation that
    /// is still starting. A reservation that has not stood within
    /// `SWAP_RESERVATION_OPEN` of its launch was abandoned by its
    /// coordinator: it no longer counts as starting, and is failed under the
    /// same lock first. The handle's temp and out dirs stay.
    #[must_use = "durability barrier; check the result"]
    pub fn begin_agent_swap(
        &self,
        source: &AgentState,
        request: &AgentLaunchRequest,
        scope: AgentLaunchScope,
    ) -> Result<AgentLaunchBatch> {
        self.begin_agent_swap_with(source, request, scope, jiff::Timestamp::now)
    }

    /// [`Store::begin_agent_swap`] reading the present from `clock` once the
    /// lock is held.
    fn begin_agent_swap_with(
        &self,
        source: &AgentState,
        request: &AgentLaunchRequest,
        scope: AgentLaunchScope,
        clock: impl FnOnce() -> jiff::Timestamp,
    ) -> Result<AgentLaunchBatch> {
        self.commit(|txn| {
            let (_cache, base_agents, _resume_outcomes) = snapshot::catch_up_rollup(txn.paths)?;
            let now = clock();
            let abandoned = abandoned_swaps(&base_agents, source, now);
            for row in &abandoned {
                txn.append(&self.agent_launch_event(
                    &reservation_identity(row),
                    AgentLaunchState::Failed,
                    &scope.session_name,
                    &scope.cwd,
                    None,
                    None,
                    None,
                    None,
                ))?;
            }
            let base_agents = if abandoned.is_empty() {
                base_agents
            } else {
                snapshot::catch_up_rollup(txn.paths)?.1
            };
            let identity = swap_identity(&base_agents, source, request, || {
                crate::agents::room_accounts(
                    &txn.paths.workspace_record,
                    None,
                    &crate::config::MachineConfig::load_lenient(),
                )
                .map_err(Box::new)
                .map_err(StoreErr::from)
            })?;
            let mut event = self.agent_launch_event(
                &identity,
                AgentLaunchState::Starting,
                &scope.session_name,
                &scope.cwd,
                scope.branch.as_deref(),
                scope.description.as_deref(),
                None,
                None,
            );
            event.timestamp = now;
            txn.append(&event)?;
            Ok(AgentLaunchBatch {
                identities: vec![identity],
                scope,
            })
        })
    }

    /// Fail a swap reservation that has not stood. Once its row has stood the
    /// write is refused under the same lock: the replacement holds the agent.
    /// The same read says whether another writer failed the reservation first
    /// and whether any session the swap would replace still lives.
    #[must_use = "durability barrier; check the result"]
    pub fn abort_agent_swap(
        &self,
        identity: &AgentLaunchIdentity,
        scope: &AgentLaunchScope,
    ) -> Result<SwapAbort> {
        self.commit(|txn| {
            let (_cache, agents, _resume_outcomes) = snapshot::catch_up_rollup(txn.paths)?;
            let epoch = identity.launch.epoch.unwrap_or(0);
            if crate::agents::state::epoch_stood(agents.iter(), identity.launch_id(), epoch) {
                return Ok(SwapAbort::Bound);
            }
            txn.append(&self.agent_launch_event(
                identity,
                AgentLaunchState::Failed,
                &scope.session_name,
                &scope.cwd,
                scope.branch.as_deref(),
                None,
                None,
                None,
            ))?;
            let cancelled = agents.iter().any(|row| {
                row.launch_key() == identity.launch_id()
                    && row.epoch == epoch
                    && row.agent_id.is_provisional()
                    && row.session_over()
            });
            Ok(if swap_source_ended(agents.iter(), identity) {
                SwapAbort::Ended
            } else if cancelled {
                SwapAbort::Cancelled
            } else {
                SwapAbort::Aborted
            })
        })
    }

    /// Whether every session a swap would replace is over: what a stop leaves
    /// once it has ended the agent.
    pub fn swap_source_ended(&self, identity: &AgentLaunchIdentity) -> Result<bool> {
        Ok(swap_source_ended(self.audit_rows()?.iter(), identity))
    }

    fn reserve_agent_launch_batch(
        &self,
        requests: &[AgentLaunchRequest],
        scope: AgentLaunchScope,
        check: impl FnOnce(&[&AgentState], jiff::Timestamp) -> std::result::Result<(), String>,
    ) -> Result<AgentLaunchBatch> {
        let batch = self.commit(|txn| {
            let (_cache, base_agents, _resume_outcomes) = snapshot::catch_up_rollup(txn.paths)?;
            let launched_at = jiff::Timestamp::now();
            let rows: Vec<&AgentState> = base_agents.iter().collect();
            check(&rows, launched_at).map_err(StoreErr::AgentLaunchIdentity)?;
            let accounts = if requests
                .iter()
                .any(|request| request.login == LaunchLogin::RoomDefault)
            {
                crate::agents::room_accounts(
                    &txn.paths.workspace_record,
                    None,
                    &crate::config::MachineConfig::load_lenient(),
                )
                .map_err(Box::new)?
            } else {
                crate::agents::RoomAccounts::default()
            };
            let identities = allocate_agent_launch_identities(requests, &base_agents, &accounts)?;
            let events = identities
                .iter()
                .map(|identity| {
                    let mut event = self.agent_launch_event(
                        identity,
                        AgentLaunchState::Starting,
                        &scope.session_name,
                        &scope.cwd,
                        scope.branch.as_deref(),
                        scope.description.as_deref(),
                        None,
                        None,
                    );
                    event.timestamp = launched_at;
                    event
                })
                .collect::<Vec<_>>();
            for event in &events {
                txn.append(event)?;
            }
            Ok(AgentLaunchBatch { identities, scope })
        })?;
        // No retained row held an allocated name, so whatever its directories
        // hold belongs to an earlier, pruned agent. The committed row reserves
        // the name, so the removal runs outside the workspace lock.
        for identity in &batch.identities {
            if let Err(err) = self.inner.paths.release_handle_dirs(&identity.name) {
                warn!(error = %err, handle = %identity.name, "could not remove an earlier holder's temp and out dirs");
            }
        }
        Ok(batch)
    }

    /// Mark every identity in a same-process launch batch failed. Each identity
    /// commits in slice order so partial-failure and wake behavior match the
    /// original launch transitions.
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
            txn.append(&self.agent_launch_event(
                identity,
                AgentLaunchState::Failed,
                &scope.session_name,
                &scope.cwd,
                scope.branch.as_deref(),
                None,
                None,
                None,
            ))
        })
    }

    /// Cancel a swap reservation that has no pane yet; its wrapper may no
    /// longer bind it. False when the reservation has stood or is over.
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

    /// Cancel a launch that no wrapper has bound, or accept its existing failure.
    /// The caller first confirms that no pane hosts it and waits the stop bound;
    /// this transaction refuses a row that gained a process or a session meanwhile.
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
            let (_cache, agents, _resume_outcomes) = snapshot::catch_up_rollup(txn.paths)?;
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
            txn.append(&self.agent_launch_event(
                &reservation_identity(agent),
                AgentLaunchState::Failed,
                session_name,
                cwd,
                None,
                None,
                None,
                None,
            ))?;
            Ok(true)
        })
    }

    /// Bind one launch (provisional reservation or resumed session row) to the
    /// pane observed by its wrapper. Only fresh launches supply a prompt
    /// digest; resumes and forks supply `None`.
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
                let (_cache, agents, _resume_outcomes) = snapshot::catch_up_rollup(txn.paths)?;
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
                None,
                None,
                Some(pane_id),
                system_prompt_digest,
            ))
        })
    }

    /// Persist a resumed session's stable identity and wrapper pane.
    ///
    /// The owner names the agent process the row belongs to, and `login` the
    /// account that process runs under, which becomes the row's stamp. The
    /// attach carries `launch`'s epoch, which fences it on a later epoch's row.
    ///
    /// Once the attach is durable, a parked session leaves the pending-recovery
    /// record. A seeded session stays pending until its rebirth confirms the
    /// tab.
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
            let (_cache, agents, _resume_outcomes) = snapshot::catch_up_rollup(txn.paths)?;
            if let Some((launch_id, epoch)) = launch_id
                .zip(launch.and_then(|launch| launch.epoch))
                .filter(|(_, epoch)| *epoch > 0)
                && !crate::agents::state::epoch_stood(agents.iter(), launch_id, epoch)
                && agents.iter().any(|row| {
                    row.launch_key() == launch_id
                        && row.epoch == epoch
                        && row.agent_id.is_provisional()
                        && row.session_over()
                })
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

    /// Record the warnings the exec wrapper printed for one launch; an empty
    /// list clears the previous launch's warnings on the row.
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

    /// Mark one provisional launch failed across a wrapper or restart process
    /// boundary, retaining only evidence available in that process.
    #[must_use = "durability barrier; check the result"]
    pub fn fail_agent_launch(
        &self,
        identity: &AgentLaunchIdentity,
        session_name: &str,
        cwd: &Path,
    ) -> Result<()> {
        self.commit(|txn| {
            txn.append(&self.agent_launch_event(
                identity,
                AgentLaunchState::Failed,
                session_name,
                cwd,
                None,
                None,
                None,
                None,
            ))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn agent_launch_event(
        &self,
        identity: &AgentLaunchIdentity,
        state: AgentLaunchState,
        session_name: &str,
        cwd: &Path,
        branch: Option<&str>,
        description: Option<&str>,
        pane_id: Option<&crate::ids::PaneId>,
        system_prompt_digest: Option<&str>,
    ) -> EventEnvelope {
        let runtime_owner = pane_id.map(|_| {
            runtime::current_process_owner(RuntimeOwnerKind::Agent, identity.agent_id.as_str())
        });
        EventEnvelope::agent_launched(
            self.inner.paths.workspace_id.clone(),
            session_name,
            &identity.kind,
            AgentLaunchPayload {
                system_prompt_digest: system_prompt_digest.map(ToOwned::to_owned),
                agent_id: identity.agent_id.clone(),
                launch_id: Some(identity.launch_id().clone()),
                agent_name: identity.name.clone(),
                agent_name_explicit: identity.name_explicit,
                launch: identity.launch.clone(),
                state,
                run_id: identity.run_id.clone(),
                pane_id: pane_id.cloned(),
                runtime_owner,
                worktree_path: Some(cwd.to_string_lossy().into_owned()),
                worktree_branch: branch.map(ToOwned::to_owned),
                prompt: identity
                    .prompt
                    .as_deref()
                    .filter(|prompt| !prompt.trim().is_empty())
                    .map(ToOwned::to_owned),
                description: description
                    .map(str::trim)
                    .filter(|description| !description.is_empty())
                    .map(ToOwned::to_owned),
            },
        )
    }

    /// Rotate the active event log when it exceeds `min_bytes`, preserving
    /// the agent rollup across the archive boundary.
    ///
    /// Boundary steps under the workspace and publish locks:
    /// 1. Project the current event log's agent rollup, merge it with the existing carryover, and
    ///    persist before the rename so a rotation crash leaves both files coherent.
    /// 2. Rename the active log into `log/archive/`. UUIDv7 filenames keep archives sorted
    ///    chronologically without an external index.
    /// 3. Advance the durable generation.
    /// 4. Retract the published `latest.json` and drop the fold base, then rebuild both from the
    ///    merged rollup so neither depends on the rotated log.
    ///
    /// After the boundary releases the publish lock, reacquire the workspace
    /// lock and prune archives older than `archive_older_than` when set.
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

    /// Truncate the event log at its first invalid frame and republish the
    /// snapshot caches from what survives — the answer to a post-power-cut
    /// corpse (`rimz gc`, and the publish tail's self-heal). Locks in the
    /// canonical workspace → publish order, the same nesting rotation uses;
    /// an intact log is a read-only no-op.
    ///
    /// After a cut, both persisted fold bases are retracted before the
    /// rebuild: their extents describe bytes the truncation removed, and once
    /// the log regrows an offset-only stamp could alias into fresh frames —
    /// the same hazard rotation answers by retract-and-rebuild. The rebuild
    /// re-folds the repaired log from zero and republishes both. An
    /// in-memory cursor heals itself: its offset either regresses (a
    /// reload), or its warm fold lands mid-frame in regrown bytes, fails the
    /// frame CRC, and retries cold.
    #[must_use = "durability barrier; check the result"]
    pub fn repair_event_log(&self) -> Result<event_log::RepairOutcome> {
        self.commit_boundary(|paths| {
            let outcome = event_log::repair(&paths.events_log)?;
            let rollup = outcome.truncated().then_some(RollupInvalidation::Drop);
            Ok((outcome, rollup))
        })
    }
}

fn write_workspace_record(
    txn: &mut Txn<'_>,
    workspace: &ResolvedWorkspace,
    rimz_target: Option<(PathBuf, String, bool)>,
) -> Result<()> {
    let prior = record::read_optional(&txn.paths.workspace_record)?;
    let record = workspace_record_preserving_room_state(prior.as_ref(), workspace, rimz_target);
    if prior.as_ref().is_none_or(|prior| {
        prior.project_root != record.project_root
            || prior.session_name != record.session_name
            || prior.root_class != record.root_class
            || (record.host_pid_ns.is_some() && prior.host_pid_ns != record.host_pid_ns)
    }) {
        txn.force_publish();
    }
    record::write(txn.paths, &record)?;
    Ok(())
}

/// A re-record keeps the room state only the owner flows set: the room-owning
/// binary, its host PID namespace, the account launch defaults, and the hosts
/// the user ran without. Everything else is rebuilt from the resolved workspace.
fn workspace_record_preserving_room_state(
    prior: Option<&record::WorkspaceRecord>,
    workspace: &ResolvedWorkspace,
    rimz_target: Option<(PathBuf, String, bool)>,
) -> record::WorkspaceRecord {
    let mut record = record::WorkspaceRecord::from_resolved(workspace);
    if let Some(prior) = prior {
        record.pins.clone_from(&prior.pins);
        record.skipped.clone_from(&prior.skipped);
        record.agent_shell.clone_from(&prior.agent_shell);
        record.terminal_path.clone_from(&prior.terminal_path);
        record
            .remote_control_off
            .clone_from(&prior.remote_control_off);
    }
    match rimz_target {
        Some((rimz_bin, rimz_build, stamp_host_ns)) => {
            record.rimz_bin = Some(rimz_bin);
            record.rimz_build = Some(rimz_build);
            if stamp_host_ns && !crate::config::Isolation::process_in_mount_view() {
                record.host_pid_ns = crate::proc::pid_namespace_id().map(ToOwned::to_owned);
            } else if let Some(prior) = prior {
                record.host_pid_ns.clone_from(&prior.host_pid_ns);
            }
        }
        None => {
            if let Some(prior) = prior {
                record.rimz_bin.clone_from(&prior.rimz_bin);
                record.rimz_build.clone_from(&prior.rimz_build);
                record.host_pid_ns.clone_from(&prior.host_pid_ns);
            }
        }
    }
    record
}

fn allocate_agent_launch_identities(
    requests: &[AgentLaunchRequest],
    agents: &snapshot::AgentRollup,
    accounts: &crate::agents::RoomAccounts,
) -> Result<Vec<AgentLaunchIdentity>> {
    // Retained ended rows keep their names reserved so an address stays
    // unambiguous until rotation prunes the row at the retention boundary.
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
        let mut launch = request.launch.clone();
        let login = match &request.login {
            LaunchLogin::RoomDefault => accounts.name(&request.kind).map_err(Box::new)?,
            LaunchLogin::Pinned(name) => name.clone(),
        };
        launch.login = (!login.is_default()).then_some(login);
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

/// Whether every session of `identity`'s launch other than its own
/// reservation is over.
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

/// The identity of a swap of `source`'s agent, decided over every retained
/// row: the source must be a live holder row of a launch with no reservation
/// still starting, and the new epoch is one past the highest on the launch.
fn swap_identity(
    agents: &snapshot::AgentRollup,
    source: &AgentState,
    request: &AgentLaunchRequest,
    accounts: impl FnOnce() -> Result<crate::agents::RoomAccounts>,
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
    let login = match &request.login {
        LaunchLogin::RoomDefault => accounts()?.name(&request.kind).map_err(Box::new)?,
        LaunchLogin::Pinned(name) => name.clone(),
    };
    let mut params = request.launch.clone();
    params.login = (!login.is_default()).then_some(login);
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

/// A swap reservation that is still starting: provisional, unbound, not over.
fn is_open_swap(row: &AgentState) -> bool {
    row.agent_id.is_provisional() && row.epoch > 0 && !row.launch_bound && !row.session_over()
}

/// The open reservations of `source`'s launch launched longer ago than
/// [`SWAP_RESERVATION_OPEN`]: their coordinator died before placing or
/// binding them.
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

/// The launch identity a reservation row was written with, enough to fail it.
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
