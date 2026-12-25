//! Agent lifecycle ingestion policy and automatic event-log rotation gate.

use std::time::Duration;

use crate::agents::context::reading::{DecodedReading, RetiredReading};
use crate::agents::lifecycle::{
    self, LifecycleEvent, LifecycleSignal, Transition, TransitionKind, TurnPhase,
};
use crate::agents::{
    AgentLifecycleObservation, AgentState, AgentStatus, SessionOrigin, SpawnedSubagent, ToolEffect,
};
use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, AgentSessionId, EventId, LoginName, WorkspaceId};
use crate::pane::{PaneRef, RuntimeOwner};
use crate::store::event::{self, EventEnvelope};
use crate::store::{session_death, snapshot::AgentRollup};

use super::{Store, debounce};
use crate::store::Result;

pub use crate::disk::retention::DEFAULT_EVENT_LOG_ROTATE_BYTES;
const AUTO_ROTATE_DEBOUNCE: Duration = Duration::from_secs(60);
const AUTO_ROTATE_STAMP: &str = "auto-rotate.stamp";

pub struct AgentLifecycleIntent<'a> {
    pub session_name: &'a str,
    pub agent_kind: AgentKind,
    pub event_name: &'a str,
    pub observation: &'a AgentLifecycleObservation,
    pub spawned_subagents: &'a [SpawnedSubagent],
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentLifecycleReceipt {
    pub prior_status: Option<AgentStatus>,
    pub transition: Option<Transition>,
    pub waiting_cleared: bool,
    /// Open native ask id carried by the row immediately before this event
    /// cleared its wait, so downstream transcript writers can match permission
    /// asks that wrote no `TranscriptKind::Ask` entry.
    pub cleared_ask_id: Option<crate::ids::AskId>,
    pub primary_event_id: Option<EventId>,
    pub events: Vec<LifecycleEvent>,
    pub rotation_due: bool,
    /// Set when the observation belongs to an ephemeral side conversation,
    /// which is never an agent session.
    pub side_conversation: Option<SideConversation>,
    /// The event came from a process a later swap of its row's launch moved
    /// past: the log keeps it, the fold ignores it, and it triggers and
    /// derives nothing. It carries no events.
    pub stale: bool,
    /// The event's row is a session another session of its agent replaced:
    /// it may still trigger session-level effects, never agent-level ones.
    pub replaced: bool,
    /// A hibernation entry stands for the session, so the provider's observation
    /// was neither logged nor applied and triggers nothing: only the wrapper
    /// ends a hibernating session.
    pub fenced: bool,
}

impl AgentLifecycleReceipt {
    fn clear_stale_effects(&mut self) {
        self.transition = None;
        self.waiting_cleared = false;
        self.cleared_ask_id = None;
        self.events.clear();
    }
}

/// A side conversation's receipt: the card owner hosting it, resolved at this
/// hook when a live root proves the instance, and whether that host's own turn
/// is running.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SideConversation {
    pub host: Option<AgentSessionId>,
    pub host_running: bool,
}

struct StagedLifecycleEvent {
    envelope: EventEnvelope,
    event: Option<LifecycleEvent>,
    transition: Option<Transition>,
}

struct LifecycleStaging<'a> {
    workspace_id: &'a WorkspaceId,
    intent: &'a AgentLifecycleIntent<'a>,
    agents: &'a AgentRollup,
    login: Option<LoginName>,
    staged: Vec<StagedLifecycleEvent>,
}

impl Store {
    /// Recover reactor inputs without appending the ingress lifecycle again.
    pub fn recover_hook_lifecycle(
        &self,
        envelope: &EventEnvelope,
    ) -> Result<Option<AgentLifecycleReceipt>> {
        let Some(mut receipt) = recover_receipt(envelope) else {
            return Ok(None);
        };
        let event::EventKind::AgentLifecycle(payload) = envelope.kind() else {
            return Ok(Some(receipt));
        };
        let Some(agent_id) = payload.observation.agent_id.as_ref() else {
            return Ok(Some(receipt));
        };
        if receipt.side_conversation.is_some() {
            return Ok(Some(receipt));
        }
        let rollup = self.pending_rollup()?;
        let kind = AgentKind::new_unchecked(envelope.source.clone());
        let row = rollup.agents.find(&kind, agent_id);
        (receipt.stale, receipt.replaced) =
            session_place(&rollup.agents, row, &payload.observation);
        if receipt.stale {
            receipt.clear_stale_effects();
        }
        Ok(Some(receipt))
    }
}

/// Whether an observation on `row` is stale (from a process a swap moved
/// past) and whether `row` is a session another session of its agent
/// replaced. An event stamped with the holder's epoch is that holder
/// continuing in this row, not a late one. Neither answer moves when the
/// fold applies the event: a stale event folds to nothing, and an event
/// that makes its row the holder is its continuation.
fn session_place(
    agents: &crate::store::snapshot::AgentRollup,
    row: Option<&AgentState>,
    observation: &AgentLifecycleObservation,
) -> (bool, bool) {
    let Some(row) = row else {
        return (false, false);
    };
    let stale = crate::store::snapshot::observation_stale_on(observation, row);
    let members = crate::agents::state::launch_members(agents.iter(), &row.kind, row.launch_key());
    let held_at = members
        .iter()
        .filter(|member| member.stands())
        .map(|member| member.epoch)
        .max();
    let continues = observation.launch_id.as_ref() == Some(row.launch_key())
        && held_at <= Some(observation.launch.epoch.unwrap_or(0));
    let replaced = crate::agents::state::LaunchHolders::new(members).replaced(row) && !continues;
    (stale, replaced)
}

fn recover_receipt(envelope: &EventEnvelope) -> Option<AgentLifecycleReceipt> {
    let event::EventKind::AgentLifecycle(payload) = envelope.kind() else {
        return None;
    };
    let observation = payload.observation;
    let mut receipt = AgentLifecycleReceipt {
        primary_event_id: Some(envelope.event_id.clone()),
        ..Default::default()
    };
    if observation.origin == Some(SessionOrigin::SideConversation) {
        receipt.side_conversation = Some(SideConversation::default());
        return Some(receipt);
    }
    let agent_id = observation.agent_id?;
    let transition = if let Some(replay) = payload.replay.as_ref() {
        receipt.prior_status = replay.prior_status;
        receipt.waiting_cleared = replay.waiting_cleared;
        receipt.cleared_ask_id = replay.cleared_ask_id.clone();
        let transition = Transition {
            next: lifecycle::LifecycleState {
                status: replay.status,
                phase: replay.phase,
                compacting: replay.compacting,
            },
            kind: TransitionKind::from_replay(&replay.transition),
            compaction_closed: replay.compaction_closed,
            waiting_cleared: replay.waiting_cleared,
            opened_turn: replay.opened_turn,
            ping: replay.ping,
        };
        receipt.transition = Some(transition);
        transition
    } else {
        lifecycle::step(
            None,
            None,
            lifecycle::PriorTurnIds::default(),
            &observation.signal,
        )
    };
    let mut event = LifecycleEvent::new(
        envelope.event_id.clone(),
        envelope.timestamp,
        envelope.workspace_id.clone(),
        AgentKind::new_unchecked(envelope.source.clone()),
        agent_id,
        observation.agent_name,
        observation.parent_agent_id,
        observation.signal,
        receipt.prior_status,
        transition,
    );
    if let Some(replay) = payload.replay {
        event.transition = replay.transition;
    }
    receipt.events.push(event);
    Some(receipt)
}

impl Store {
    /// Apply lifecycle append policy and report whether the CLI should launch
    /// the existing detached event-log rotation command.
    #[must_use = "durability barrier; check the result"]
    pub fn append_agent_lifecycle(
        &self,
        intent: AgentLifecycleIntent<'_>,
    ) -> Result<AgentLifecycleReceipt> {
        self.append_agent_lifecycle_with_threshold(intent, DEFAULT_EVENT_LOG_ROTATE_BYTES)
    }

    fn append_agent_lifecycle_with_threshold(
        &self,
        intent: AgentLifecycleIntent<'_>,
        rotation_threshold: u64,
    ) -> Result<AgentLifecycleReceipt> {
        self.commit(|txn| {
            let rollup = self.pending_rollup()?;
            let agents = &rollup.agents;
            let known_side = intent
                .observation
                .agent_id
                .as_ref()
                .is_some_and(|agent_id| rollup.is_side_session(agent_id));
            let mut staging =
                LifecycleStaging::new(&self.inner.paths.workspace_id, &intent, agents);
            let event_at = txn.ingress.map(|(_, at)| *at);
            let mut receipt = staging.stage_events(
                known_side,
                |agent_id| {
                    crate::store::hibernate::read(txn.paths)
                        .iter()
                        .any(|entry| {
                            entry.kind == intent.agent_kind
                                && &entry.agent_id == agent_id
                                && match (event_at, &entry.restart) {
                                    (Some(at), Some(order)) => {
                                        at >= entry.since.min(order.ordered_at)
                                    }
                                    _ => true,
                                }
                        })
                },
                || match super::read_room_accounts(txn.paths)
                    .and_then(|accounts| accounts.name(&intent.agent_kind))
                {
                    Ok(name) => (!name.is_default()).then_some(name),
                    Err(err) => {
                        tracing::warn!(error = %err, kind = %intent.agent_kind, "hook-first account unavailable; leaving the row unstamped");
                        None
                    }
                },
                |agent_id| {
                    crate::store::agent_context::read_one(
                        &self.inner.runtime,
                        intent.agent_kind.as_str(),
                        agent_id.as_str(),
                    )
                    .and_then(|record| {
                        record
                            .context
                            .tokens
                            .as_ref()
                            .map(|tokens| tokens.decode_reading(record.context.observed_at))
                    })
                },
            );
            if known_side || receipt.fenced {
                return Ok(receipt);
            }
            if let Some((_, at)) = txn.ingress {
                for staged in &mut staging.staged {
                    staged.envelope.timestamp = *at;
                    if let Some(event) = &mut staged.event {
                        event.at = *at;
                    }
                    if let Some((event, transition)) = staged.event.as_ref().zip(staged.transition) {
                        let mut payload: event::AgentLifecyclePayload = serde_json::from_str(staged.envelope.params.get())
                            .map_err(crate::disk::atomic::AtomicErr::Json)
                            .map_err(crate::store::event_log::EventLogErr::from)?;
                        payload.replay = Some(event::HookLifecycleReplay {
                            prior_status: event.prior_status, status: event.status,
                            phase: event.phase, transition: event.transition.clone(),
                            compaction_closed: event.compaction_closed,
                            waiting_cleared: event.waiting_cleared,
                            cleared_ask_id: event
                                .waiting_cleared
                                .then(|| receipt.cleared_ask_id.clone())
                                .flatten(),
                            compacting: transition.next.compacting,
                            opened_turn: transition.opened_turn, ping: transition.ping,
                        });
                        staged.envelope.params = serde_json::value::to_raw_value(&payload)
                            .map_err(crate::disk::atomic::AtomicErr::Json)
                            .map_err(crate::store::event_log::EventLogErr::from)?;
                    }
                }
            }
            let envelopes = staging
                .staged
                .iter()
                .map(|staged| staged.envelope.clone())
                .collect::<Vec<_>>();
            if !receipt.stale
                && matches!(
                    intent.observation.signal,
                    LifecycleSignal::CompactionEnded { failed: false, .. }
                )
                && let Some((predecessor, successor)) = intent
                .observation
                .compacted_from
                .as_ref()
                .and_then(|id| agents.find(&intent.agent_kind, id))
                .zip(intent.observation.agent_id.as_ref())
                && predecessor.agent_id != *successor
            {
                self.rebind_queued_messages(txn, predecessor, successor, intent.session_name)?;
            }
            txn.append_batch(&envelopes)?;
            let pending_bytes = if txn.staged {
                let mut pending = self.pending_hook_events();
                pending.extend_from_slice(&txn.events);
                crate::store::event_log::encode_batch(&pending)?.len() as u64
            } else {
                0
            };
            receipt.rotation_due = !receipt.stale
                && !staging.staged.is_empty()
                && claim_rotation(txn.paths, rotation_threshold, pending_bytes);
            staging.close_lifecycle_receipt(&mut receipt);

            Ok(receipt)
        })
    }
}

/// Whether the event log crossed the rotation threshold, claiming the debounce
/// stamp when it did.
fn claim_rotation(paths: &StatePaths, rotation_threshold: u64, pending_bytes: u64) -> bool {
    let stamp = paths.cache_dir.join(AUTO_ROTATE_STAMP);
    let log_bytes = std::fs::metadata(&paths.events_log).map_or(0, |metadata| metadata.len());
    log_bytes.saturating_add(pending_bytes) >= rotation_threshold
        && debounce::claim(&stamp, AUTO_ROTATE_DEBOUNCE)
}

#[cfg(test)]
pub(crate) struct PlannedLifecycleEvent {
    pub(crate) envelope: EventEnvelope,
    pub(crate) event_name: Option<String>,
    pub(crate) agent_id: Option<AgentSessionId>,
    pub(crate) signal: LifecycleSignal,
    pub(crate) origin: Option<SessionOrigin>,
    pub(crate) is_state_snapshot: bool,
    pub(crate) background_shells: Option<crate::agents::BackgroundShellReport>,
    pub(crate) reconciled_interrupted: bool,
}

#[cfg(test)]
pub(crate) struct PlannedLifecycleEvents {
    pub(crate) receipt: AgentLifecycleReceipt,
    pub(crate) events: Vec<PlannedLifecycleEvent>,
}

#[cfg(test)]
pub(crate) fn plan_lifecycle_events(
    workspace_id: &WorkspaceId,
    intent: &AgentLifecycleIntent<'_>,
    agents: &AgentRollup,
    known_side: bool,
    read_sidecar_reading: impl FnOnce(&AgentSessionId) -> Option<DecodedReading>,
) -> PlannedLifecycleEvents {
    let mut staging = LifecycleStaging::new(workspace_id, intent, agents);
    let mut receipt = staging.stage_events(known_side, |_| false, || None, read_sidecar_reading);
    staging.close_lifecycle_receipt(&mut receipt);
    let parent_unparked_end = matches!(
        intent.observation.signal,
        LifecycleSignal::TurnEnded {
            parked_on_background: false,
            ..
        }
    );
    let events = staging
        .staged
        .into_iter()
        .map(|item| {
            let (event_name, agent_id, signal, origin, is_state_snapshot, background_shells) =
                if let event::EventKind::AgentLifecycle(payload) = item.envelope.kind() {
                    let is_snapshot = payload.observation.is_state_snapshot();
                    (
                        payload.event_name,
                        payload.observation.agent_id,
                        payload.observation.signal,
                        payload.observation.origin,
                        is_snapshot,
                        payload.observation.background_shells,
                    )
                } else {
                    (
                        None,
                        None,
                        intent.observation.signal.clone(),
                        None,
                        false,
                        None,
                    )
                };
            let reconciled_interrupted = matches!(
                event_name.as_deref(),
                Some("SubagentAdopted" | "SubagentReconciled")
            ) && intent.spawned_subagents.iter().any(|child| {
                child.interrupted
                    && (child.finished || parent_unparked_end)
                    && agent_id.as_ref() == Some(&child.child_agent_id)
            });
            PlannedLifecycleEvent {
                envelope: item.envelope,
                event_name,
                agent_id,
                signal,
                origin,
                is_state_snapshot,
                background_shells,
                reconciled_interrupted,
            }
        })
        .collect();
    PlannedLifecycleEvents { receipt, events }
}

impl<'a> LifecycleStaging<'a> {
    fn new(
        workspace_id: &'a WorkspaceId,
        intent: &'a AgentLifecycleIntent<'a>,
        agents: &'a AgentRollup,
    ) -> Self {
        Self {
            workspace_id,
            intent,
            agents,
            login: None,
            staged: Vec::new(),
        }
    }

    fn close_lifecycle_receipt(&mut self, receipt: &mut AgentLifecycleReceipt) {
        if receipt.stale {
            receipt.clear_stale_effects();
        } else {
            receipt.events = self
                .staged
                .iter_mut()
                .filter_map(|item| item.event.take())
                .collect();
        }
    }

    fn stage_events(
        &mut self,
        known_side: bool,
        is_fenced: impl FnOnce(&AgentSessionId) -> bool,
        resolve_login: impl FnOnce() -> Option<LoginName>,
        read_sidecar_reading: impl FnOnce(&AgentSessionId) -> Option<DecodedReading>,
    ) -> AgentLifecycleReceipt {
        let intent = self.intent;
        let agents = self.agents;
        if known_side || intent.observation.origin == Some(SessionOrigin::SideConversation) {
            let host = session_death::side_conversation_host(
                agents,
                &intent.agent_kind,
                intent.observation,
            );
            let mut receipt = AgentLifecycleReceipt {
                side_conversation: Some(SideConversation {
                    host: host.map(|host| host.agent_id.clone()),
                    host_running: host.is_some_and(|host| host.status == AgentStatus::Running),
                }),
                ..Default::default()
            };
            if known_side {
                return receipt;
            }
            receipt.primary_event_id = Some(self.stage(
                intent.event_name,
                &event::observation_for_event(intent.observation),
                None,
                None,
            ));
            return receipt;
        }

        let row = intent
            .observation
            .agent_id
            .as_ref()
            .and_then(|agent_id| agents.find(&intent.agent_kind, agent_id));
        let prior_status = row.map(|agent| agent.status);
        if !intent.event_name.starts_with("rimz.")
            && intent.observation.agent_id.as_ref().is_some_and(is_fenced)
        {
            return AgentLifecycleReceipt {
                prior_status,
                fenced: true,
                ..Default::default()
            };
        }
        // Read before the fold.
        let (stale, replaced) = session_place(agents, row, intent.observation);
        let (transition, append_primary) =
            primary_lifecycle_decision(agents, &intent.agent_kind, intent.observation);
        // Only hook-first roots take the room default; launched rows and children keep their
        // account.
        let creates_row =
            |agent_id: &AgentSessionId| agents.find(&intent.agent_kind, agent_id).is_none();
        if intent
            .observation
            .agent_id
            .as_ref()
            .is_some_and(creates_row)
            || intent
                .spawned_subagents
                .iter()
                .any(|child| creates_row(&child.child_agent_id))
        {
            self.login = resolve_login();
        }
        let primary_event_id = if append_primary {
            let mut observation = event::observation_for_event(intent.observation);
            if !stale {
                stamp_compaction_evidence(
                    &intent.agent_kind,
                    row,
                    &mut observation,
                    transition,
                    read_sidecar_reading,
                );
            }
            if prior_status.is_none() {
                // The event that creates a row carries its lane, whatever the signal,
                // and a native child's is its parent's: a row without one is in no lane.
                observation.launch.lane = intent.observation.launch.lane.clone().or_else(|| {
                    let parent = intent.observation.parent_agent_id.as_ref()?;
                    agents.find(&intent.agent_kind, parent)?.lane.clone()
                });
                observation.launch.login = ingress_login(
                    agents,
                    &intent.agent_kind,
                    &observation,
                    self.login.as_ref(),
                );
            }
            Some(self.stage(intent.event_name, &observation, prior_status, transition))
        } else {
            None
        };
        // A stale event or superseded turn report keeps its own record and derives
        // nothing.
        if !stale && !transition.is_some_and(Transition::is_superseded_turn_report) {
            self.derive_lifecycle_events(transition);
        }
        let waiting_cleared = transition.is_some_and(|transition| transition.waiting_cleared);
        let cleared_ask_id = waiting_cleared
            .then(|| {
                row.and_then(|agent| agent.open_ask.as_ref())
                    .map(|ask| ask.id.clone())
            })
            .flatten();
        AgentLifecycleReceipt {
            prior_status,
            transition,
            waiting_cleared,
            cleared_ask_id,
            primary_event_id,
            stale,
            replaced,
            ..Default::default()
        }
    }

    fn derive_lifecycle_events(&mut self, primary_transition: Option<Transition>) {
        let intent = self.intent;
        let agents = self.agents;
        if intent.observation.is_state_snapshot() {
            return;
        }
        if matches!(
            intent.observation.signal,
            LifecycleSignal::SubagentStarted | LifecycleSignal::SubagentStopped { .. }
        ) && let (Some(child_id), Some(parent_id)) = (
            intent.observation.agent_id.as_ref(),
            intent.observation.parent_agent_id.as_ref(),
        ) && agents.iter().any(|state| {
            state.kind == intent.agent_kind
                && state.agent_id == *child_id
                && state.parent_agent_id.is_none()
        }) {
            self.append_adoption(
                parent_id,
                intent.observation.clone(),
                intent.observation.signal.clone(),
                primary_transition,
            );
        }

        // A provider can raise a child's native prompt on the parent session. The
        // child's completion of the keyed call is the answer edge, so it clears the
        // parent's wait; any other child tool leaves a real parent ask open.
        if let LifecycleSignal::ToolUsed {
            native_key: Some(key),
            ..
        } = &intent.observation.signal
            && let Some(parent_id) = intent.observation.parent_agent_id.as_ref()
            && let Some(parent) = agents.find(&intent.agent_kind, parent_id)
            && parent.status == AgentStatus::Waiting
            && parent
                .open_ask
                .as_ref()
                .and_then(|ask| ask.native_key.as_ref())
                == Some(key)
        {
            let observation = AgentLifecycleObservation::new(
                Some(parent_id.clone()),
                LifecycleSignal::ToolUsed {
                    effect: ToolEffect::Observed,
                    name: None,
                    native_key: Some(key.clone()),
                    turn_id: None,
                },
            );
            let transition = lifecycle_transition(agents, &intent.agent_kind, &observation)
                .expect("derived answer has parent identity");
            self.stage(
                "SubagentAskAnswered",
                &observation,
                Some(parent.status),
                Some(transition),
            );
        }

        // Reverse pass: adopt or reconcile provider-evidenced children, closing any
        // returned child on an unparked parent turn end. A child already under this
        // root that still awaits its spawn metadata takes it through the adoption,
        // closed in the same record when it is finished.
        if intent.observation.parent_agent_id.is_none()
            && matches!(
                intent.observation.signal,
                LifecycleSignal::ToolUsed { .. } | LifecycleSignal::TurnEnded { .. }
            )
            && let Some(parent_id) = intent.observation.agent_id.as_ref()
        {
            let parent_unparked_end = matches!(
                intent.observation.signal,
                LifecycleSignal::TurnEnded {
                    parked_on_background: false,
                    ..
                }
            );
            let parent_pane = intent.observation.pane_id.clone().or_else(|| {
                agents
                    .find(&intent.agent_kind, parent_id)
                    .and_then(|parent| parent.pane.as_ref())
                    .map(|pane| pane.pane_id.clone())
            });
            for child in intent.spawned_subagents {
                let child_state = agents.find(&intent.agent_kind, &child.child_agent_id);
                let child_finished = child.finished || parent_unparked_end;
                let errored = child_state.is_some_and(|state| state.status == AgentStatus::Failed);
                let signal = if child_finished {
                    LifecycleSignal::SubagentStopped { errored }
                } else {
                    unfinished_adoption_signal(child_state)
                };
                let mut observation = AgentLifecycleObservation::new(
                    Some(child.child_agent_id.clone()),
                    signal.clone(),
                );
                observation.subagent_outcome =
                    matches!(signal, LifecycleSignal::SubagentStopped { .. })
                        .then(|| child_state.and_then(|state| state.subagent_outcome))
                        .flatten();
                observation.agent_name = child.agent_name.clone();
                observation.launch.role = child.role.clone();
                observation.launch.model = child.model.clone();
                observation.task = child.role.clone().or_else(|| child.prompt.clone());
                observation.prompt = crate::agents::SanitizedPrompt::new(child.prompt.as_deref());
                observation.usage = child.usage.clone();
                observation.pane_id = parent_pane.clone();
                let parented = child_state.is_some_and(|state| state.parent_agent_id.is_some());
                if !parented || child_state.is_some_and(awaits_spawn_metadata) {
                    self.append_adoption(parent_id, observation, signal, None);
                } else if child_finished {
                    self.append_reconciliation(parent_id, observation);
                }
            }
        }

        if intent.observation.parent_agent_id.is_none()
            && !matches!(intent.observation.signal, LifecycleSignal::Ended)
            && let Some(agent_id) = intent.observation.agent_id.as_ref()
        {
            let (pane, owner) = session_death::observed_placement(intent.observation);
            for forked in agents.iter().filter(|agent| {
                forked_from_resumed(
                    agent,
                    (agent.pane.as_ref(), agent.runtime_owner.as_ref()),
                    &intent.agent_kind,
                    agent_id,
                    (pane.as_ref(), owner.as_ref()),
                )
            }) {
                self.stage(
                    "ReapedSuperseded",
                    &AgentLifecycleObservation::new(
                        Some(forked.agent_id.clone()),
                        LifecycleSignal::Ended,
                    ),
                    None,
                    None,
                );
            }
        }
    }

    /// Adopt an unseen child or an unjoined root under `parent_id`, or give a child
    /// already under it its spawn metadata, refusing a row parented elsewhere or
    /// stamped on another pane. The adopted row takes its parent's login and lane
    /// (after the fold strips any root launch identity it copied from the parent
    /// process environment).
    fn append_adoption(
        &mut self,
        parent_id: &AgentSessionId,
        mut observation: AgentLifecycleObservation,
        signal: LifecycleSignal,
        primary_transition: Option<Transition>,
    ) {
        let Some(child_id) = observation.agent_id.clone() else {
            return;
        };
        if child_id == *parent_id {
            return;
        }
        let child_state = self.agents.find(&self.intent.agent_kind, &child_id);
        let (root_parent_id, parent_kind) =
            root_parent(self.agents, &self.intent.agent_kind, parent_id);
        if child_state
            .and_then(|state| state.parent_agent_id.as_ref())
            .is_some_and(|parent| *parent != root_parent_id)
            || child_state
                .and_then(|state| state.pane.as_ref())
                .is_some_and(|pane| observation.pane_id.as_ref() != Some(&pane.pane_id))
        {
            return;
        }
        observation.signal = signal;
        let parent = self.agents.find(&self.intent.agent_kind, parent_id);
        observation.launch.login =
            parent.map_or_else(|| self.login.clone(), |parent| parent.login.clone());
        // A native child the adoption creates or adopts belongs to its parent's lane.
        if observation.launch.lane.is_none() {
            observation.launch.lane = parent.and_then(|parent| parent.lane.clone());
        }
        observation.parent_agent_id = Some(root_parent_id);
        if parent_kind != self.intent.agent_kind {
            observation.launch.parent_agent_kind = Some(parent_kind);
        }
        let transition = primary_transition.map_or_else(
            || {
                lifecycle_transition(self.agents, &self.intent.agent_kind, &observation)
                    .expect("derived adoption has child identity")
            },
            |primary| {
                lifecycle::step(
                    Some(&primary.next),
                    None,
                    lifecycle::PriorTurnIds::default(),
                    &observation.signal,
                )
            },
        );
        let prior_status = primary_transition
            .map(|primary| primary.next.status)
            .or_else(|| child_state.map(|state| state.status));
        self.stage(
            "SubagentAdopted",
            &observation,
            prior_status,
            Some(transition),
        );
    }

    fn append_reconciliation(
        &mut self,
        parent_id: &AgentSessionId,
        mut observation: AgentLifecycleObservation,
    ) {
        let Some(child_id) = observation.agent_id.clone() else {
            return;
        };
        let (root_parent_id, parent_kind) =
            root_parent(self.agents, &self.intent.agent_kind, parent_id);
        let Some(child_state) = self.agents.find(&self.intent.agent_kind, &child_id) else {
            return;
        };
        if child_state.parent_agent_id.as_ref() != Some(&root_parent_id)
            || child_state
                .pane
                .as_ref()
                .is_some_and(|pane| observation.pane_id.as_ref() != Some(&pane.pane_id))
        {
            return;
        }
        let model_changed = observation
            .launch
            .model
            .as_ref()
            .is_some_and(|model| child_state.model.as_ref() != Some(model));
        let merged_usage = observation.usage.merge(Some(&child_state.usage), None);
        let tokens_changed = !merged_usage.same_provider_facts(&child_state.usage);
        // Provider-settled truth (or an unparked parent turn end while the parent
        // transcript still names the child) closes a child the rollup still holds
        // open or carrying background shells/scripts, even when the provider has no
        // new metadata to carry with the close. Once terminal with no shells or
        // scripts, the metadata delta remains the reconciliation dedupe.
        if !matches!(
            child_state.status,
            AgentStatus::Running | AgentStatus::Waiting
        ) && !child_state.runs_background_work()
            && !model_changed
            && !tokens_changed
        {
            return;
        }
        observation.agent_name = None;
        observation.launch.role = None;
        observation.task = None;
        observation.prompt = None;
        observation.parent_agent_id = Some(root_parent_id);
        if parent_kind != self.intent.agent_kind {
            observation.launch.parent_agent_kind = Some(parent_kind);
        }
        let errored = child_state.status == AgentStatus::Failed;
        observation.signal = LifecycleSignal::SubagentStopped { errored };
        observation.subagent_outcome = child_state.subagent_outcome;
        let transition = lifecycle_transition(self.agents, &self.intent.agent_kind, &observation)
            .expect("derived reconciliation has child identity");
        let prior_status = Some(child_state.status);
        self.stage(
            "SubagentReconciled",
            &observation,
            prior_status,
            Some(transition),
        );
    }

    fn stage(
        &mut self,
        event_name: &str,
        observation: &AgentLifecycleObservation,
        prior_status: Option<AgentStatus>,
        transition: Option<Transition>,
    ) -> EventId {
        let envelope = EventEnvelope::agent_lifecycle(
            self.workspace_id.clone(),
            self.intent.session_name,
            self.intent.agent_kind.as_str(),
            event_name,
            observation,
        );
        let event_id = envelope.event_id.clone();
        let event = observation
            .agent_id
            .as_ref()
            .zip(transition)
            .map(|(agent_id, transition)| {
                LifecycleEvent::new(
                    event_id.clone(),
                    envelope.timestamp,
                    envelope.workspace_id.clone(),
                    self.intent.agent_kind.clone(),
                    agent_id.clone(),
                    observation.agent_name.clone(),
                    observation.parent_agent_id.clone(),
                    observation.signal.clone(),
                    prior_status,
                    transition,
                )
            });
        self.staged.push(StagedLifecycleEvent {
            envelope,
            event,
            transition,
        });
        event_id
    }
}

/// Compute the lifecycle transition for `observation` against `agents` and whether the store
/// writer appends its primary event to the event log.
fn primary_lifecycle_decision(
    agents: &AgentRollup,
    kind: &AgentKind,
    observation: &AgentLifecycleObservation,
) -> (Option<Transition>, bool) {
    let transition = lifecycle_transition(agents, kind, observation);
    let append_primary = append_lifecycle_event(
        &observation.signal,
        transition,
        observation.parent_agent_id.is_some()
            || observation.end_reason.is_some()
            || observation.subagent_outcome.is_some()
            || observation.background_scripts.is_some()
            || observation.background_shells.is_some()
            || observation.usage.is_reading_cleared(),
    );
    (transition, append_primary)
}

fn stamp_compaction_evidence(
    kind: &AgentKind,
    row: Option<&AgentState>,
    observation: &mut AgentLifecycleObservation,
    transition: Option<Transition>,
    read_sidecar_reading: impl FnOnce(&AgentSessionId) -> Option<DecodedReading>,
) {
    if observation.is_state_snapshot() {
        return;
    }
    if matches!(observation.signal, LifecycleSignal::Compacting) {
        if row.is_none_or(|agent| agent.compacting_since.is_none())
            && observation.compaction_evidence.is_none()
            && let Some(agent_id) = observation.agent_id.as_ref()
            && let Some(evidence) =
                read_sidecar_reading(agent_id).and_then(RetiredReading::from_decoded)
        {
            observation.compaction_evidence = Some(evidence);
        }
        return;
    }
    let mode = crate::store::message::transition_mode(observation);
    if !transition.is_some_and(|transition| {
        crate::store::snapshot::compaction_retires_usage(
            kind.as_str(),
            row,
            &observation.signal,
            mode,
            transition,
        )
    }) {
        return;
    }
    let pending = row
        .and_then(|agent| agent.pending_compaction_evidence)
        .filter(|evidence| *evidence != RetiredReading::default());
    if row.is_some_and(|agent| agent.compacting_since.is_some()) || pending.is_some() {
        if observation.retired_context_tokens.is_none()
            && let Some(pending) = pending
        {
            observation.retired_context_tokens = pending.occupancy_tokens;
        }
        return;
    }
    if observation.compaction_evidence.is_some()
        || observation.retired_context_tokens.is_some()
        || matches!(
            observation.signal,
            LifecycleSignal::CompactionEnded {
                auto: Some(true),
                ..
            }
        )
        || !crate::agents::spec_by_kind(kind.as_str())
            .is_some_and(|spec| spec.capabilities.context_lags_compaction)
    {
        return;
    }
    let Some(agent_id) = observation.agent_id.as_ref() else {
        return;
    };
    if let Some(evidence) = read_sidecar_reading(agent_id).and_then(RetiredReading::from_decoded) {
        observation.compaction_evidence = Some(evidence);
        observation.retired_context_tokens = evidence.occupancy_tokens;
    }
}

fn lifecycle_transition(
    agents: &AgentRollup,
    kind: &AgentKind,
    observation: &AgentLifecycleObservation,
) -> Option<Transition> {
    let agent_id = observation.agent_id.as_ref()?;
    let prior = agents.find(kind, agent_id);
    Some(AgentState::transition(
        prior,
        &observation.signal,
        crate::store::message::transition_mode(observation),
    ))
}

/// The supersession an attach completes for the card it binds to `pane` and `owner`. The exec
/// wrapper attaches a resumed card's spawned provider after the spawn, so a provider that forked
/// and registered first spoke before its process named the card's instance.
pub(super) fn superseded_on_attach(
    workspace_id: &WorkspaceId,
    session_name: &str,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    pane: &PaneRef,
    owner: &RuntimeOwner,
    agents: &AgentRollup,
) -> Option<EventEnvelope> {
    let card = agents.find(kind, agent_id)?;
    agents
        .iter()
        .any(|speaker| {
            speaker.parent_agent_id.is_none()
                && speaker.ended_at.is_none()
                && speaker.resumed_at.is_none()
                && forked_from_resumed(
                    card,
                    (Some(pane), Some(owner)),
                    &speaker.kind,
                    &speaker.agent_id,
                    (speaker.pane.as_ref(), speaker.runtime_owner.as_ref()),
                )
        })
        .then(|| {
            EventEnvelope::agent_lifecycle(
                workspace_id.clone(),
                session_name,
                kind.as_str(),
                "ReapedSuperseded",
                &AgentLifecycleObservation::new(Some(agent_id.clone()), LifecycleSignal::Ended),
            )
        })
}

/// Whether root session `speaker` of `kind`, placed at `speaker_at`, ends `resumed`, placed at
/// `resumed_at`. The exec wrapper's resume stamp revives the card it resumed until that card's
/// provider speaks; a provider that forks on resume speaks as another session on the same pane
/// and agent process instead, and that ends the revival rather than the next debounced reap.
fn forked_from_resumed(
    resumed: &AgentState,
    resumed_at: (Option<&PaneRef>, Option<&RuntimeOwner>),
    kind: &AgentKind,
    speaker: &AgentSessionId,
    speaker_at: (Option<&PaneRef>, Option<&RuntimeOwner>),
) -> bool {
    resumed.kind == *kind
        && resumed.agent_id != *speaker
        && resumed.parent_agent_id.is_none()
        && resumed.ended_at.is_none()
        && resumed.resumed_at.is_some()
        && session_death::same_instance_placement(resumed_at, speaker_at)
}

fn root_parent(
    agents: &AgentRollup,
    kind: &AgentKind,
    parent_id: &AgentSessionId,
) -> (AgentSessionId, AgentKind) {
    let parent = agents.find(kind, parent_id);
    (
        parent
            .and_then(|state| state.parent_agent_id.clone())
            .unwrap_or_else(|| parent_id.clone()),
        parent
            .and_then(|state| state.parent_agent_kind.clone())
            .unwrap_or_else(|| kind.clone()),
    )
}

/// Signal for adopting a child whose provider evidence proves only spawn, not
/// completion. Because durable `SubagentAdopted` records carry only a
/// [`LifecycleSignal`] (and replay recomputes status/phase solely through
/// `lifecycle::step`), this maps every live `(AgentStatus, TurnPhase)` pair
/// totally to a signal that preserves its status, phase, open ask, and turn
/// clocks, using `SubagentStarted` only for an unseen or ended row. A running
/// row between tools takes a keyless `AskResolved`, which `lifecycle::step`
/// ignores outside a waiting row, so the adoption opens no turn.
fn unfinished_adoption_signal(child_state: Option<&AgentState>) -> LifecycleSignal {
    let Some(state) = child_state.filter(|state| state.ended_at.is_none()) else {
        return LifecycleSignal::SubagentStarted;
    };
    match (state.status, state.phase) {
        (AgentStatus::Running | AgentStatus::Paused, TurnPhase::Parked) => {
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: true,
                turn_id: None,
            }
        }
        (AgentStatus::Running | AgentStatus::Paused, TurnPhase::Acting) => {
            LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                native_key: None,
                turn_id: None,
            }
        }
        (AgentStatus::Running | AgentStatus::Paused, TurnPhase::Reasoning | TurnPhase::Idle) => {
            LifecycleSignal::AskResolved { native_key: None }
        }
        (AgentStatus::Waiting, _) => match state.open_ask.as_ref() {
            Some(ask) => LifecycleSignal::AwaitingInput {
                kind: ask.kind,
                ask_id: Some(ask.id.clone()),
                detail: ask.detail.clone(),
                extra_questions: ask.extra_questions,
                native_key: ask.native_key.clone(),
                granted_mode: ask.granted_mode,
                permission_tool: ask.permission_tool.clone(),
                plan_excerpt: ask.plan_excerpt.clone(),
            },
            None => LifecycleSignal::AwaitingInput {
                kind: lifecycle::AskKind::Permission,
                ask_id: None,
                detail: None,
                extra_questions: 0,
                native_key: None,
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            },
        },
        (AgentStatus::Success, _) => LifecycleSignal::SubagentStopped { errored: false },
        (AgentStatus::Failed, _) => LifecycleSignal::SubagentStopped { errored: true },
        (AgentStatus::Idle | AgentStatus::Sleeping, _) => {
            LifecycleSignal::TurnInterrupted { turn_id: None }
        }
    }
}

/// Whether a running child joined by its pane at its first hook still lacks the spawn
/// metadata (type name, role, prompt) that only its parent's transcript carries.
fn awaits_spawn_metadata(state: &AgentState) -> bool {
    state.ended_at.is_none()
        && !state.name_explicit
        && state.role.is_none()
        && state.prompt.is_none()
}

fn ingress_login(
    agents: &AgentRollup,
    kind: &AgentKind,
    observation: &AgentLifecycleObservation,
    default: Option<&LoginName>,
) -> Option<LoginName> {
    if let Some(parent_id) = observation.parent_agent_id.as_ref() {
        let parent_kind = observation
            .launch
            .parent_agent_kind
            .as_ref()
            .unwrap_or(kind);
        if let Some(parent) = agents
            .find(parent_kind.as_str(), parent_id)
            .filter(|parent| parent.kind == *kind)
        {
            return parent.login.clone();
        }
        return default.cloned();
    }
    let adopts_launch = agents.iter().any(|agent| {
        agent.kind == *kind
            && agent.agent_id.is_provisional()
            && (observation
                .agent_name
                .as_ref()
                .is_some_and(|name| agent.name.as_ref() == Some(name))
                || observation.pane_id.as_ref().is_some_and(|pane| {
                    agent
                        .pane
                        .as_ref()
                        .is_some_and(|bound| &bound.pane_id == pane)
                }))
    });
    if adopts_launch {
        None
    } else {
        default.cloned()
    }
}

fn append_lifecycle_event(
    signal: &LifecycleSignal,
    transition: Option<Transition>,
    carries_fold_input: bool,
) -> bool {
    carries_fold_input
        || !matches!(
            signal,
            LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                ..
            }
        )
        || transition.is_some_and(|transition| {
            transition.compaction_closed
                || transition.waiting_cleared
                || matches!(transition.kind, TransitionKind::Reconciled { .. })
        })
}

#[cfg(test)]
#[path = "lifecycle/rotation_tests.rs"]
mod rotation_tests;

#[cfg(test)]
#[path = "lifecycle/tests.rs"]
mod tests;
