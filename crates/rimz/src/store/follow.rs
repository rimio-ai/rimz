use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use crate::agents::lifecycle::{
    LifecycleEvent, LifecycleSignal, LifecycleState, PriorTurnIds, step, turn_ids_after,
};
use crate::agents::{AgentState, AgentStatus, SessionOrigin};
use crate::disk::paths::StatePaths;
use crate::ids::{AgentKind, AgentSessionId, PaneId};
use crate::ids::{EventId, WorkspaceId};
use crate::store::event::{EventKind, SignalName, SignalSource};
use crate::store::{event_log, session_death, snapshot};
use jiff::Timestamp;
use serde::Serialize;
use serde_json::{Map, Value};

type AgentKey = (AgentKind, AgentSessionId);
const ENDED_STATES_RETAINED: usize = 256;
const MAX_POLL_RETRIES: usize = 8;

pub(crate) struct LaunchTail {
    paths: StatePaths,
    cursor: event_log::LogExtent,
}

impl LaunchTail {
    pub(crate) fn from_cursor(paths: StatePaths, cursor: event_log::LogExtent) -> Self {
        Self { paths, cursor }
    }

    pub(crate) fn poll(
        &mut self,
        visit: impl FnMut(crate::store::event::EventEnvelope),
    ) -> Result<Vec<String>, EventFollowErr> {
        self.poll_with(
            visit,
            |archive, end, length| {
                (end != length).then(|| {
                    format!(
                        "lifecycle event-log archive tail could not be read: {}",
                        archive.display()
                    )
                })
            },
            || {},
        )
    }

    fn poll_with(
        &mut self,
        mut visit: impl FnMut(crate::store::event::EventEnvelope),
        mut after_archive: impl FnMut(&Path, u64, u64) -> Option<String>,
        mut before_active_read: impl FnMut(),
    ) -> Result<Vec<String>, EventFollowErr> {
        let mut warnings = Vec::new();
        for _ in 0..MAX_POLL_RETRIES {
            let generation = snapshot::lifecycle_log_generation(&self.paths);
            if generation > self.cursor.generation {
                let needed =
                    usize::try_from(generation - self.cursor.generation).unwrap_or(usize::MAX);
                let archives = event_log::newest_archives(&self.paths.events_archive_dir, needed)?;
                if snapshot::lifecycle_log_generation(&self.paths) != generation {
                    continue;
                }
                let complete = archives.len() == needed;
                if !complete {
                    warnings.push(format!(
                        "lifecycle event-log archive gap: needed {needed} generation(s), found {}",
                        archives.len()
                    ));
                }
                for (index, archive) in archives.iter().enumerate() {
                    let start = if complete && index == 0 {
                        self.cursor.offset
                    } else {
                        0
                    };
                    let Some((end, length)) =
                        event_log::visit_existing_from_offset(archive, start, &mut visit)?
                    else {
                        warnings.push(format!(
                            "lifecycle event-log archive disappeared before it could be read: {}",
                            archive.display()
                        ));
                        continue;
                    };
                    if let Some(warning) = after_archive(archive, end, length) {
                        warnings.push(warning);
                    }
                }
                self.cursor = event_log::LogExtent {
                    generation,
                    offset: 0,
                };
                if snapshot::lifecycle_log_generation(&self.paths) != generation {
                    continue;
                }
            } else if generation < self.cursor.generation {
                warnings.push(format!(
                    "lifecycle event-log generation moved backward from {} to {}; resuming at the active log",
                    self.cursor.generation, generation
                ));
                self.cursor = event_log::LogExtent {
                    generation,
                    offset: 0,
                };
            }
            before_active_read();
            if event_log::log_len(&self.paths.events_log)? < self.cursor.offset {
                if snapshot::lifecycle_log_generation(&self.paths) != generation {
                    continue;
                }
                break;
            }
            let mut pending = Vec::new();
            match event_log::visit_from_offset(
                &self.paths.events_log,
                self.cursor.offset,
                |event| pending.push(event),
            ) {
                Ok(end) => {
                    if snapshot::lifecycle_log_generation(&self.paths) != generation {
                        continue;
                    }
                    for event in pending {
                        visit(event);
                    }
                    self.cursor.offset = end;
                    break;
                }
                Err(err) if err.is_corruption() => {
                    if snapshot::lifecycle_log_generation(&self.paths) != generation {
                        continue;
                    }
                    return Err(err.into());
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(warnings)
    }
}

#[derive(Clone, Debug)]
struct FollowState {
    lifecycle: LifecycleState,
    open_ask_key: Option<String>,
    started_turn_id: Option<String>,
    superseded_turn_id: Option<String>,
    closed_turn_id: Option<String>,
    launch: Option<AgentSessionId>,
    epoch: u32,
    pane_id: Option<PaneId>,
    ended: bool,
    parent_agent_id: Option<AgentSessionId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EventFollowBatch {
    pub events: Vec<FollowEvent>,
    pub warnings: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum EventFollowErr {
    #[error(transparent)]
    Snapshot(#[from] crate::store::snapshot::SnapshotErr),
    #[error(transparent)]
    EventLog(#[from] crate::store::event_log::EventLogErr),
}

pub struct EventFollower {
    tail: LaunchTail,
    agents: FollowedAgents,
}

#[derive(Default)]
struct FollowedAgents {
    states: BTreeMap<AgentKey, FollowState>,
    ended: VecDeque<AgentKey>,
}

impl EventFollower {
    pub fn open(paths: StatePaths, replay: bool) -> Result<Self, EventFollowErr> {
        if replay {
            let cursor = event_log::LogExtent {
                generation: snapshot::lifecycle_log_generation(&paths),
                offset: 0,
            };
            return Ok(Self {
                tail: LaunchTail::from_cursor(paths, cursor),
                agents: FollowedAgents::default(),
            });
        }
        let rollup = snapshot::catch_up_rollup(&paths)?;
        let (cursor, agents) = (rollup.extent(), rollup.agents);
        let mut ended = Vec::new();
        let states = agents
            .iter()
            .map(|agent| {
                let key = (agent.kind.clone(), agent.agent_id.clone());
                if let Some(ended_at) = agent.ended_at {
                    ended.push((ended_at, key.clone()));
                }
                let state = FollowState {
                    lifecycle: agent.lifecycle(),
                    open_ask_key: open_ask_key(agent),
                    started_turn_id: agent.started_turn_id.clone(),
                    superseded_turn_id: agent.superseded_turn_id.clone(),
                    closed_turn_id: agent.closed_turn_id.clone(),
                    launch: agent.launch_id.clone(),
                    epoch: agent.epoch,
                    pane_id: agent.pane.as_ref().map(|pane| pane.pane_id.clone()),
                    ended: agent.ended_at.is_some(),
                    parent_agent_id: agent.parent_agent_id.clone(),
                };
                (key, state)
            })
            .collect();
        ended.sort();
        let mut agents = FollowedAgents {
            states,
            ended: ended.into_iter().map(|(_, key)| key).collect(),
        };
        agents.prune_ended();
        Ok(Self {
            tail: LaunchTail::from_cursor(paths, cursor),
            agents,
        })
    }

    pub fn poll(&mut self) -> Result<EventFollowBatch, EventFollowErr> {
        let mut events = Vec::new();
        let warnings = self.tail.poll_with(
            |envelope| events.extend(self.agents.fold(&envelope)),
            |_, _, _| None,
            || {},
        )?;
        Ok(EventFollowBatch { events, warnings })
    }
}

impl FollowedAgents {
    fn prune_ended(&mut self) {
        while self.ended.len() > ENDED_STATES_RETAINED {
            if let Some(key) = self.ended.pop_front() {
                self.states.remove(&key);
            }
        }
    }

    fn fold(&mut self, envelope: &crate::store::event::EventEnvelope) -> Option<FollowEvent> {
        if let Some(signal) = SignalEvent::from_envelope(envelope) {
            return Some(FollowEvent::Signal(signal));
        }
        let payload = match envelope.kind() {
            EventKind::AgentLifecycle(payload) => payload,
            EventKind::AgentAttach(attach) => {
                self.fold_attach(&envelope.source, &attach);
                return None;
            }
            EventKind::SessionRebirth => {
                for state in self.states.values_mut() {
                    state.pane_id = None;
                }
                return None;
            }
            _ => return None,
        };
        let observation = &payload.observation;
        if observation.origin == Some(SessionOrigin::SideConversation) {
            return None;
        }
        let agent_id = observation.agent_id.clone()?;
        let kind = AgentKind::new_unchecked(envelope.source.clone());
        let key = (kind.clone(), agent_id.clone());
        let prior = self.states.get(&key);
        if prior.is_some_and(|state| {
            snapshot::observation_stale_at(
                observation,
                state.launch.as_ref(),
                state.epoch,
                state.pane_id.as_ref(),
                state.ended,
            )
        }) {
            return None;
        }
        let event_name = payload.event_name.as_deref();
        let prior_parent = prior.map(|state| &state.parent_agent_id);
        let (launch, epoch) = if snapshot::adopts_root(event_name, prior_parent) {
            (None, 0)
        } else {
            launch_after(prior, observation)
        };
        let parent_agent_id = snapshot::parent_after(
            prior_parent,
            event_name,
            observation
                .parent_agent_id
                .as_deref()
                .map(str::trim)
                .filter(|parent| !parent.is_empty())
                .map(AgentSessionId::from),
        );
        let pane_id = snapshot::observation_pane_id(observation)
            .cloned()
            .or_else(|| prior.and_then(|state| state.pane_id.clone()));
        if observation.is_state_snapshot() {
            let next = AgentState::snapshot_transition(
                prior.map(|state| &state.lifecycle),
                &observation.signal,
            )
            .next;
            let state = self.states.entry(key.clone()).or_insert(FollowState {
                lifecycle: next,
                open_ask_key: None,
                started_turn_id: None,
                superseded_turn_id: None,
                closed_turn_id: None,
                launch: None,
                epoch: 0,
                pane_id: None,
                ended: false,
                parent_agent_id: None,
            });
            state.lifecycle = next;
            state.open_ask_key = None;
            (state.launch, state.epoch) = (launch, epoch);
            state.pane_id = pane_id;
            state.ended = false;
            state.parent_agent_id = parent_agent_id;
            self.ended.retain(|ended| ended != &key);
            return None;
        }
        let turn_ids = PriorTurnIds {
            started: prior.and_then(|state| state.started_turn_id.as_deref()),
            superseded: prior.and_then(|state| state.superseded_turn_id.as_deref()),
            closed: prior.and_then(|state| state.closed_turn_id.as_deref()),
        };
        let mut transition = step(
            prior.map(|state| &state.lifecycle),
            prior.and_then(|state| state.open_ask_key.as_deref()),
            turn_ids,
            &observation.signal,
        );
        if matches!(observation.signal, LifecycleSignal::Ended)
            && session_death::reaped_end_rests_at_idle(
                payload.event_name.as_deref(),
                prior.map(|state| state.lifecycle.status),
            )
        {
            transition.next.status = AgentStatus::Idle;
        }
        let event = FollowEvent::Lifecycle(Box::new(LifecycleEvent::new(
            envelope.event_id.clone(),
            envelope.timestamp,
            envelope.workspace_id.clone(),
            kind,
            agent_id,
            observation.agent_name.clone(),
            observation.parent_agent_id.clone(),
            observation.signal.clone(),
            prior.map(|state| state.lifecycle.status),
            transition,
        )));
        let open_ask_key = match &observation.signal {
            LifecycleSignal::AwaitingInput {
                ask_id: Some(_),
                native_key,
                ..
            } => native_key.clone(),
            LifecycleSignal::AwaitingInput { ask_id: None, .. } => None,
            _ if transition.next.status != crate::agents::AgentStatus::Waiting => None,
            _ => prior.and_then(|state| state.open_ask_key.clone()),
        };
        let (started_turn_id, superseded_turn_id, closed_turn_id) =
            turn_ids_after(turn_ids, &observation.signal, transition.opened_turn);
        let ended = matches!(observation.signal, LifecycleSignal::Ended);
        self.states.insert(
            key.clone(),
            FollowState {
                lifecycle: transition.next,
                open_ask_key,
                started_turn_id,
                superseded_turn_id,
                closed_turn_id,
                launch,
                epoch,
                pane_id,
                ended,
                parent_agent_id,
            },
        );
        self.ended.retain(|ended| ended != &key);
        if ended {
            self.ended.push_back(key);
        }
        self.prune_ended();
        Some(event)
    }

    fn fold_attach(&mut self, source: &str, attach: &crate::store::event::AgentAttachPayload) {
        let key = (AgentKind::new_unchecked(source), attach.agent_id.clone());
        let Some(state) = self.states.get_mut(&key) else {
            return;
        };
        let epoch = attach.epoch.unwrap_or(0);
        if let Some(launch) = &attach.launch_id
            && state.launch.as_ref() == Some(launch)
            && state.epoch > epoch
        {
            return;
        }
        if let Some(launch) = &attach.launch_id {
            state.launch = Some(launch.clone());
        }
        if let Some(epoch) = attach.epoch {
            state.epoch = state.epoch.max(epoch);
        }
        state.pane_id = Some(attach.pane_id.clone());
    }
}

fn launch_after(
    prior: Option<&FollowState>,
    observation: &crate::agents::AgentLifecycleObservation,
) -> (Option<AgentSessionId>, u32) {
    let launch = prior.and_then(|state| state.launch.clone());
    let mut epoch = prior.map_or(0, |state| state.epoch);
    if observation.parent_agent_id.is_none() && launch.is_some() && observation.launch_id == launch
    {
        epoch = epoch.max(observation.launch.epoch.unwrap_or(0));
    }
    (launch, epoch)
}

fn open_ask_key(agent: &AgentState) -> Option<String> {
    agent
        .open_ask
        .as_ref()
        .and_then(|ask| ask.native_key.clone())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub enum FollowEvent {
    Lifecycle(Box<LifecycleEvent>),
    Signal(SignalEvent),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SignalEvent {
    pub v: u8,
    pub event_id: EventId,
    pub at: Timestamp,
    pub workspace_id: WorkspaceId,
    pub name: SignalName,
    pub payload: Map<String, Value>,
    pub source: SignalSource,
}

impl SignalEvent {
    pub fn from_envelope(envelope: &crate::store::event::EventEnvelope) -> Option<Self> {
        let EventKind::Signal(payload) = envelope.kind() else {
            return None;
        };
        Some(Self {
            v: 1,
            event_id: envelope.event_id.clone(),
            at: envelope.timestamp,
            workspace_id: envelope.workspace_id.clone(),
            name: payload.name,
            payload: payload.payload,
            source: payload.source,
        })
    }
}

#[cfg(test)]
mod tests;
