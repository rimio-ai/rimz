use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;
use std::sync::Arc;

use jiff::Timestamp;
use tracing::debug;

use crate::agents::context::reading::{ContextFill, RetiredReading, RetiredReadings};
use crate::agents::lifecycle::{self, Transition};
use crate::agents::petname::valid_agent_name;
use crate::agents::state::{OwedContinue, SoftCompactMark, StallInterruptMark, TransitionMode};
use crate::agents::{AgentLifecycleObservation, LaunchParams, SessionOrigin};
use crate::agents::{AgentState, AgentStatus, KeptVerdict};
use crate::ids::{AgentKind, AgentSessionId, PaneId};
use crate::pane::{PaneRef, RuntimeOwner, RuntimeOwnerKind};
use crate::store::event::{
    self, AgentAttachPayload, AgentLaunchPayload, AgentLaunchState, AgentLifecyclePayload,
    EventEnvelope, EventKind, MessageEventMethod, MessageEventPayload,
};
use crate::store::message::{
    HarnessNotice, MessageBody, MessageSender, MessageStatus, SoftCompactStep,
};

mod identity;

use super::fold::FoldCarryover;
pub(crate) use identity::AgentIdentityState;
pub(super) use identity::backfill_agent_identities;
use identity::{CardIdentity, CardIdentityAllocator};

#[derive(Clone, Copy)]
struct EventStamp<'a> {
    launch: &'a AgentSessionId,
    epoch: u32,
}

impl<'a> EventStamp<'a> {
    fn of(observation: &'a AgentLifecycleObservation) -> Option<Self> {
        observation.launch_id.as_ref().map(|launch| Self {
            launch,
            epoch: observation.launch.epoch.unwrap_or(0),
        })
    }

    fn stale_on(self, row: &AgentState) -> bool {
        self.stale_at(row.launch_id.as_ref(), row.epoch)
    }

    fn stale_at(self, launch: Option<&AgentSessionId>, epoch: u32) -> bool {
        launch == Some(self.launch) && epoch > self.epoch
    }
}

pub(in crate::store) fn observation_stale_on(
    observation: &AgentLifecycleObservation,
    row: &AgentState,
) -> bool {
    observation_stale_at(
        observation,
        row.launch_id.as_ref(),
        row.epoch,
        row.pane.as_ref().map(|pane| &pane.pane_id),
        row.ended_at.is_some(),
    )
}

pub(in crate::store) fn observation_stale_at(
    observation: &AgentLifecycleObservation,
    launch: Option<&AgentSessionId>,
    epoch: u32,
    pane: Option<&PaneId>,
    ended: bool,
) -> bool {
    if observation.parent_agent_id.is_some() {
        return false;
    }
    if let Some(stamp) = EventStamp::of(observation) {
        return stamp.stale_at(launch, epoch);
    }
    !ended
        && epoch > 0
        && !observation.signal.establishes_identity()
        && !matches!(
            observation.signal,
            lifecycle::LifecycleSignal::TurnStarted { .. }
        )
        && observation_pane_id(observation)
            .is_some_and(|obs_pane| pane.is_some_and(|row_pane| obs_pane != row_pane))
}

pub(in crate::store) fn observation_pane_id(
    observation: &AgentLifecycleObservation,
) -> Option<&PaneId> {
    observation
        .pane_stamp
        .as_ref()
        .map(|pane| &pane.pane_id)
        .or(observation.pane_id.as_ref())
}

fn stamp_takes(stamp: Option<EventStamp<'_>>, provisional: &AgentState) -> bool {
    match stamp {
        Some(stamp) => {
            provisional.launch_id.as_ref() == Some(stamp.launch) && provisional.epoch == stamp.epoch
        }
        None => provisional.epoch == 0,
    }
}

type AgentKey = (AgentKind, AgentSessionId);
pub(super) type LaunchInstanceKey = (AgentKind, crate::ids::PaneId, u32);
type EndedPaneKey = (AgentKind, PaneId);

pub(super) fn row_key(agent: &AgentState) -> AgentKey {
    (agent.kind.clone(), agent.agent_id.clone())
}

pub(super) fn agent_mut(agent: &mut Arc<AgentState>) -> &mut AgentState {
    if Arc::strong_count(agent) > 1 {
        super::fold::testkit::count_row_copies(1);
    }
    Arc::make_mut(agent)
}

struct RowIndex<K> {
    by_bucket: HashMap<K, BTreeSet<AgentKey>>,
    by_agent: HashMap<AgentKey, K>,
}

impl<K> Default for RowIndex<K> {
    fn default() -> Self {
        Self {
            by_bucket: HashMap::new(),
            by_agent: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Clone> RowIndex<K> {
    fn clear(&mut self) {
        self.by_bucket.clear();
        self.by_agent.clear();
    }

    fn replace(&mut self, key: &AgentKey, next: Option<K>) {
        if self.by_agent.get(key) == next.as_ref() {
            return;
        }
        self.remove(key);
        let Some(bucket) = next else {
            return;
        };
        self.by_bucket
            .entry(bucket.clone())
            .or_default()
            .insert(key.clone());
        self.by_agent.insert(key.clone(), bucket);
    }

    fn remove(&mut self, key: &AgentKey) {
        let Some(bucket) = self.by_agent.remove(key) else {
            return;
        };
        let Some(keys) = self.by_bucket.get_mut(&bucket) else {
            return;
        };
        keys.remove(key);
        if keys.is_empty() {
            self.by_bucket.remove(&bucket);
        }
    }

    fn bucket(&self, bucket: &K) -> Option<&BTreeSet<AgentKey>> {
        self.by_bucket.get(bucket)
    }

    fn is_empty(&self) -> bool {
        self.by_bucket.is_empty()
    }
}

#[derive(Default)]
struct RowIndexes {
    launch_identity: RowIndex<LaunchInstanceKey>,
    ended_by_pane: Option<RowIndex<EndedPaneKey>>,
}

impl RowIndexes {
    fn from_map(map: &BTreeMap<AgentKey, Arc<AgentState>>) -> Self {
        let mut indexes = Self::default();
        for (key, state) in map {
            indexes
                .launch_identity
                .replace(key, launch_instance_key(state));
        }
        indexes
    }

    fn replace(&mut self, key: &AgentKey, state: &AgentState) {
        self.launch_identity
            .replace(key, launch_instance_key(state));
        if let Some(ended) = &mut self.ended_by_pane {
            ended.replace(key, ended_pane_key(state));
        }
    }

    fn remove(&mut self, key: &AgentKey) {
        self.launch_identity.remove(key);
        if let Some(ended) = &mut self.ended_by_pane {
            ended.remove(key);
        }
    }

    fn clear(&mut self) {
        self.launch_identity.clear();
        self.ended_by_pane = None;
    }

    fn predecessors<'a>(
        &self,
        map: &'a BTreeMap<AgentKey, Arc<AgentState>>,
        successor: &AgentState,
    ) -> Option<(&'a AgentState, &'a AgentState)> {
        let instance = launch_instance_key(successor)?;
        let (mut stamped, mut unstamped) = (None, None);
        for candidate in self
            .launch_identity
            .bucket(&instance)?
            .iter()
            .filter(|key| key.0 == successor.kind && key.1 != successor.agent_id)
            .filter_map(|key| {
                #[cfg(test)]
                launch_identity_testkit::record_candidate_inspection();
                map.get(key)
            })
            .filter(|candidate| {
                !candidate.is_provider_subagent()
                    && crate::store::session_death::same_agent_instance(candidate, successor)
            })
            .map(Arc::as_ref)
        {
            let slot = if candidate.launch_id.is_some() {
                &mut stamped
            } else {
                &mut unstamped
            };
            *slot = match *slot {
                None => Some((candidate, candidate)),
                Some((first, latest)) => Some((
                    std::cmp::min_by(first, candidate, |a, b| {
                        (a.registered_at.is_none(), a.registered_at, &a.agent_id).cmp(&(
                            b.registered_at.is_none(),
                            b.registered_at,
                            &b.agent_id,
                        ))
                    }),
                    std::cmp::max_by(latest, candidate, |a, b| {
                        (a.registered_at, &a.agent_id).cmp(&(b.registered_at, &b.agent_id))
                    }),
                )),
            };
        }
        stamped.or(unstamped)
    }

    fn direct_predecessor_end_reason(
        &mut self,
        map: &BTreeMap<AgentKey, Arc<AgentState>>,
        carried: &[Arc<AgentState>],
        identity: &CardIdentityAllocator,
        successor: &AgentState,
    ) -> Option<crate::agents::SessionEndReason> {
        let pane = successor.pane.as_ref()?;
        let ended = self.ended_by_pane.get_or_insert_with(|| {
            let mut index = RowIndex::default();
            for (key, state) in map {
                index.replace(key, ended_pane_key(state));
            }
            index
        });
        if ended.is_empty() && carried.is_empty() {
            return None;
        }
        let live_candidates = (!ended.is_empty())
            .then(|| ended.bucket(&(successor.kind.clone(), pane.pane_id.clone())))
            .flatten()
            .into_iter()
            .flat_map(|keys| keys.iter())
            .filter(|key| key.1 != successor.agent_id)
            .filter_map(|key| map.get(key))
            .map(Arc::as_ref);
        let carried_candidates = carried.iter().map(Arc::as_ref).filter(|candidate| {
            candidate.agent_id != successor.agent_id
                && !map.contains_key(&row_key(candidate))
                && !identity.launch_consumed(&candidate.agent_id)
                && !identity.is_side_session(&candidate.agent_id)
        });
        direct_predecessor_end_reason(live_candidates.chain(carried_candidates), successor)
    }
}

pub(super) fn launch_instance_key(state: &AgentState) -> Option<LaunchInstanceKey> {
    if state.is_provider_subagent() {
        return None;
    }
    let pane_id = state.pane.as_ref()?.pane_id.clone();
    let owner = state.runtime_owner.as_ref()?;
    (owner.kind == RuntimeOwnerKind::Agent).then(|| (state.kind.clone(), pane_id, owner.pid))
}

#[cfg(test)]
mod launch_identity_testkit {
    use std::cell::Cell;

    thread_local! {
        static CANDIDATE_INSPECTIONS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn record_candidate_inspection() {
        CANDIDATE_INSPECTIONS.set(CANDIDATE_INSPECTIONS.get() + 1);
    }

    pub(super) fn reset_candidate_inspections() {
        CANDIDATE_INSPECTIONS.set(0);
    }

    pub(super) fn candidate_inspections() -> usize {
        CANDIDATE_INSPECTIONS.get()
    }
}

fn canonical_model(model: &str) -> String {
    match model.split_once('[') {
        Some((base, _)) => base.trim_end().to_owned(),
        None => model.to_owned(),
    }
}

#[cfg(test)]
pub(super) fn reduce_agent_states(events: &[EventEnvelope]) -> Vec<AgentState> {
    let events = decode_events(events);
    reduce_agent_states_seeded_with_identity(
        BTreeMap::new(),
        AgentIdentityState::default(),
        &events,
        false,
        &FoldCarryover::default(),
    )
    .0
    .into_values()
    .map(Arc::unwrap_or_clone)
    .collect()
}

pub(super) struct FoldEvent<'a> {
    pub(super) envelope: &'a EventEnvelope,
    pub(super) kind: EventKind<'a>,
}

pub(super) fn decode_events(events: &[EventEnvelope]) -> Vec<FoldEvent<'_>> {
    events
        .iter()
        .map(|envelope| FoldEvent {
            envelope,
            kind: envelope.kind(),
        })
        .collect()
}

pub(super) fn unstamp_for_rebirth<'a>(agents: impl IntoIterator<Item = &'a mut Arc<AgentState>>) {
    for agent in agents {
        if agent.pane.is_none() && agent.on_screen_at.is_none() && agent.kind_ordinal.is_none() {
            continue;
        }
        let agent = agent_mut(agent);
        agent.pane = None;
        agent.on_screen_at = None;
        agent.kind_ordinal = None;
    }
}

#[cfg(test)]
pub(super) fn reduce_agent_states_seeded(
    seed: BTreeMap<(AgentKind, AgentSessionId), AgentState>,
    events: &[EventEnvelope],
) -> BTreeMap<(AgentKind, AgentSessionId), AgentState> {
    let events = decode_events(events);
    let seed = seed
        .into_iter()
        .map(|(key, row)| (key, Arc::new(row)))
        .collect();
    reduce_agent_states_seeded_with_identity(
        seed,
        AgentIdentityState::default(),
        &events,
        false,
        &FoldCarryover::default(),
    )
    .0
    .into_iter()
    .map(|(key, row)| (key, Arc::unwrap_or_clone(row)))
    .collect()
}

pub(super) fn agent_event_key(event: &FoldEvent<'_>) -> Option<(AgentKind, AgentSessionId)> {
    let agent_id = match &event.kind {
        EventKind::AgentLifecycle(payload) => payload.observation.agent_id.clone()?,
        EventKind::AgentLaunch(payload) => payload.agent_id.clone(),
        EventKind::AgentAttach(payload) => payload.agent_id.clone(),
        EventKind::AgentLaunchWarnings(payload) => payload.agent_id.clone(),
        EventKind::AgentTune(payload) => payload.agent_id.clone(),
        EventKind::AgentSoftCompactClaimed(claim) => claim.agent_id.clone(),
        EventKind::Message { .. }
        | EventKind::SessionRebirth
        | EventKind::SessionDeath(_)
        | EventKind::Signal(_)
        | EventKind::Other { .. } => return None,
    };
    Some((
        AgentKind::new_unchecked(event.envelope.source.clone()),
        agent_id,
    ))
}

pub(super) fn ended_pane_key(state: &AgentState) -> Option<(AgentKind, PaneId)> {
    (!state.is_provider_subagent() && state.ended_at.is_some())
        .then(|| {
            state
                .pane
                .as_ref()
                .map(|pane| (state.kind.clone(), pane.pane_id.clone()))
        })
        .flatten()
}

fn direct_predecessor_end_reason<'a>(
    candidates: impl Iterator<Item = &'a AgentState>,
    successor: &AgentState,
) -> Option<crate::agents::SessionEndReason> {
    let predecessor = candidates
        .filter(|candidate| {
            candidate.ended_at.is_some_and(|ended_at| {
                successor
                    .registered_at
                    .is_none_or(|registered_at| ended_at <= registered_at)
            })
        })
        .max_by(|left, right| {
            (left.ended_at, left.last_activity, &left.agent_id).cmp(&(
                right.ended_at,
                right.last_activity,
                &right.agent_id,
            ))
        })?;
    let reason = predecessor
        .end_reason
        .filter(|reason| reason.successor_label().is_some())?;
    let same_process = match (
        predecessor.runtime_owner.as_ref(),
        successor.runtime_owner.as_ref(),
    ) {
        (Some(_), Some(_)) => {
            crate::store::session_death::same_agent_instance(predecessor, successor)
        }
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
    };
    same_process.then_some(reason)
}

struct ReducerState {
    map: BTreeMap<AgentKey, Arc<AgentState>>,
    identity: CardIdentityAllocator,
    indexes: RowIndexes,
    saw_session_rebirth: bool,
}

pub(super) fn reduce_agent_states_seeded_with_identity(
    seed: BTreeMap<(AgentKind, AgentSessionId), Arc<AgentState>>,
    identity_state: AgentIdentityState,
    events: &[FoldEvent<'_>],
    saw_session_rebirth: bool,
    carryover: &FoldCarryover,
) -> (
    BTreeMap<(AgentKind, AgentSessionId), Arc<AgentState>>,
    AgentIdentityState,
) {
    let mut state = ReducerState {
        identity: CardIdentityAllocator::from_map_and_state(&seed, identity_state),
        indexes: RowIndexes::from_map(&seed),
        map: seed,
        saw_session_rebirth,
    };
    for event in events {
        let envelope = event.envelope;
        match &event.kind {
            EventKind::SessionRebirth => {
                state.saw_session_rebirth = true;
                unstamp_for_rebirth(state.map.values_mut());
                state.identity.reset_ordinals();
                state.indexes.clear();
            }
            EventKind::AgentLaunch(payload) => {
                let kind = AgentKind::new_unchecked(envelope.source.clone());
                state.reduce_agent_launch(envelope, &kind, payload);
            }
            EventKind::AgentAttach(payload) => {
                let kind = AgentKind::new_unchecked(envelope.source.clone());
                state.reduce_agent_attach(envelope, &kind, payload);
            }
            EventKind::AgentLaunchWarnings(payload) => {
                let key = (
                    AgentKind::new_unchecked(envelope.source.clone()),
                    payload.agent_id.clone(),
                );
                let Some(agent) = state.map.get_mut(&key) else {
                    debug!(
                        target: "rimz::agent::binding",
                        kind = %key.0,
                        agent_id = %key.1,
                        "agent.launch_warnings event for unknown session ignored",
                    );
                    continue;
                };
                agent_mut(agent)
                    .launch_warnings
                    .clone_from(&payload.warnings);
            }
            EventKind::AgentTune(payload) => {
                let key = (
                    AgentKind::new_unchecked(envelope.source.clone()),
                    payload.agent_id.clone(),
                );
                let Some(agent) = state.map.get_mut(&key) else {
                    continue;
                };
                let _ = agent_mut(agent).tune.apply(
                    payload.setting,
                    payload.value.as_deref(),
                    envelope.timestamp,
                    payload.by.as_deref(),
                );
            }
            EventKind::AgentSoftCompactClaimed(claim) => {
                let key = (
                    AgentKind::new_unchecked(envelope.source.clone()),
                    claim.agent_id.clone(),
                );
                if let Some(agent) = state.map.get_mut(&key) {
                    stamp_reminder(agent_mut(agent), claim.compactions, Some(claim.rung));
                }
            }
            EventKind::AgentLifecycle(payload) => {
                state.reduce_lifecycle_event(envelope, payload, carryover);
            }
            EventKind::Message { method, payload } => {
                stamp_message(&mut state.map, *method, payload, envelope.timestamp);
            }
            EventKind::SessionDeath(_) => {}
            EventKind::Signal(_) => {}
            EventKind::Other {
                method: "agent.lifecycle",
                ..
            } => {
                debug!(
                    target: "rimz::agent::lifecycle",
                    event_id = %envelope.event_id,
                    "non-conforming agent.lifecycle event ignored",
                );
            }
            EventKind::Other { .. } => {}
        }
    }
    (state.map, state.identity.into_state())
}

impl ReducerState {
    fn insert(&mut self, key: AgentKey, state: AgentState) {
        self.indexes.replace(&key, &state);
        self.map.insert(key, Arc::new(state));
    }

    fn reduce_agent_attach(
        &mut self,
        event: &EventEnvelope,
        kind: &AgentKind,
        payload: &AgentAttachPayload,
    ) {
        let key = (kind.clone(), payload.agent_id.clone());
        if !self.map.contains_key(&key) && payload.launch_id.is_none() {
            debug!(
                target: "rimz::agent::binding",
                kind = %kind,
                agent_id = %payload.agent_id,
                pane_id = %payload.pane_id,
                "legacy agent.attached event for unknown session ignored",
            );
            return;
        }
        let epoch = payload.epoch.unwrap_or(0);
        if let (Some(launch), Some(row)) = (&payload.launch_id, self.map.get(&key))
            && (EventStamp { launch, epoch }).stale_on(row)
        {
            debug!(
                target: "rimz::agent::binding",
                kind = %kind,
                agent_id = %payload.agent_id,
                epoch,
                "stale agent.attached event from a replaced wrapper ignored",
            );
            return;
        }
        self.map.entry(key.clone()).or_insert_with(|| {
            Arc::new(AgentState::seed(
                kind.clone(),
                payload.agent_id.clone(),
                AgentStatus::Idle,
                event.timestamp,
            ))
        });
        if !payload.agent_id.is_provisional()
            && let (Some(launch), Some(epoch)) = (&payload.launch_id, payload.epoch)
            && let Some(provisional_key) =
                self.stamped_provisional(kind, EventStamp { launch, epoch })
        {
            self.absorb_provisional(&key, &provisional_key);
        }
        let Some(state) = self.map.get_mut(&key) else {
            return;
        };
        let state = agent_mut(state);
        state.launch_bound |= state.agent_id.is_provisional();
        if let Some(launch_id) = &payload.launch_id {
            state.set_launch_id(launch_id.clone());
        }
        if let Some(epoch) = payload.epoch {
            state.epoch = state.epoch.max(epoch);
        }
        if let Some(login) = &payload.login {
            state.login = (!login.is_default()).then(|| login.clone());
        }
        if let Some(isolation) = payload.isolation {
            state.isolation = Some(isolation);
        }
        if let Some(isolation) = payload.effective_isolation {
            state.effective_isolation = Some(isolation);
        }
        if payload.record.is_some() {
            state.record = payload.record.clone().map(Box::new);
            state.tier = payload.tier.clone().map(Box::new);
            state.middleware = payload.middleware.clone().map(Box::new);
            state.labels.clone_from(&payload.labels);
        }
        if payload.record.is_some() || payload.mode.is_some() {
            state.mode = payload.mode;
        }
        let prior_pane = state.pane.replace(PaneRef {
            pane_pid: payload.pane_pid,
            ..PaneRef::from_id(payload.pane_id.clone())
        });
        let prior_owner = state.runtime_owner.replace(payload.runtime_owner.clone());
        if !crate::store::session_death::same_instance_placement(
            (prior_pane.as_ref(), prior_owner.as_ref()),
            (state.pane.as_ref(), state.runtime_owner.as_ref()),
        ) {
            state.on_screen_at = None;
        }
        self.indexes.replace(&key, state);
    }

    fn hydrate_same_instance(&mut self, instance: &LaunchInstanceKey, carryover: &FoldCarryover) {
        for carried in carryover.same_instance(instance) {
            if self.identity.launch_consumed(&carried.agent_id)
                || self.identity.is_side_session(&carried.agent_id)
            {
                continue;
            }
            let key = row_key(carried);
            if self.map.contains_key(&key) {
                continue;
            }
            self.identity.restore_carried_row(&key, carried);
            self.indexes.replace(&key, carried);
            self.map.insert(key, Arc::clone(carried));
        }
    }

    fn reduce_lifecycle_event(
        &mut self,
        event: &EventEnvelope,
        payload: &AgentLifecyclePayload,
        carryover: &FoldCarryover,
    ) {
        let kind = AgentKind::new_unchecked(event.source.clone());
        let observation = &payload.observation;
        let Some(agent_id) = observation.agent_id.clone() else {
            debug!(
                target: "rimz::agent::lifecycle",
                event_id = %event.event_id,
                workspace = %event.workspace_id,
                kind = %kind,
                "session-less agent.lifecycle event quarantined",
            );
            return;
        };
        let key = (kind.clone(), agent_id.clone());
        if observation.origin == Some(SessionOrigin::SideConversation) {
            self.identity.mark_side_session(agent_id.clone());
            self.map.remove(&key);
            self.indexes.remove(&key);
            self.identity.release_key(&key);
        }
        if self.identity.is_side_session(&agent_id) {
            debug!(
                target: "rimz::agent::lifecycle",
                event_id = %event.event_id,
                workspace = %event.workspace_id,
                kind = %kind,
                agent_id = %agent_id,
                reason = "side conversation",
                "agent.lifecycle event quarantined",
            );
            return;
        }
        let event_is_child = observation.parent_agent_id.is_some();
        let stamp = (!event_is_child)
            .then(|| EventStamp::of(observation))
            .flatten();
        if self
            .map
            .get(&key)
            .is_some_and(|row| observation_stale_on(observation, row))
        {
            debug!(
                target: "rimz::agent::lifecycle",
                event_id = %event.event_id,
                kind = %kind,
                agent_id = %agent_id,
                epoch = stamp.map_or(0, |stamp| stamp.epoch),
                "stale agent.lifecycle event from a replaced process kept without effect",
            );
            return;
        }
        let provisional_prior = if event_is_child {
            None
        } else if self.map.contains_key(&key) {
            self.release_stamped_provisional_for_existing(&kind, &key, observation, stamp);
            None
        } else {
            self.adopt_provisional(&kind, &key, observation, stamp)
        };
        let event_name = payload.event_name.as_deref();
        let prior_owned = self.map.get(&key).cloned().or(provisional_prior);
        let prior = prior_owned.as_deref();
        if let Some(reason) = quarantine_reason(observation, prior) {
            debug!(
                target: "rimz::agent::lifecycle",
                event_id = %event.event_id,
                workspace = %event.workspace_id,
                kind = %kind,
                agent_id = %agent_id,
                reason,
                "agent.lifecycle event quarantined",
            );
            return;
        }
        if prior.is_none() && !observation.signal.establishes_identity() {
            debug!(
                target: "rimz::agent::binding",
                kind = %kind,
                agent_id = %agent_id,
                signal = ?observation.signal,
                event_name = event_name.unwrap_or(""),
                "non-start lifecycle event created an unseen session in the reducer",
            );
        }
        let adopting_root = adopts_root(event_name, prior.map(|prior| &prior.parent_agent_id));
        let mut state = assemble_agent_state(&kind, &agent_id, event.timestamp, payload, prior);
        if !self.saw_session_rebirth
            && state.launch_id.is_none()
            && let Some(instance) = launch_instance_key(&state)
        {
            self.hydrate_same_instance(&instance, carryover);
        }
        let card_identity = self.identity.assign(
            &kind,
            &agent_id,
            observation,
            prior,
            adopting_root,
            &self.map,
        );
        state.name = Some(card_identity.name);
        state.name_explicit = card_identity.name_explicit;
        state.kind_ordinal = Some(card_identity.kind_ordinal);
        if prior.is_none()
            && matches!(
                observation.signal,
                lifecycle::LifecycleSignal::CompactionEnded { .. }
            )
        {
            state.compacted_awaiting_prompt = state.compacted_awaiting_prompt.or_else(|| {
                let predecessor = observation.compacted_from.as_ref()?;
                self.map
                    .get(&(kind.clone(), predecessor.clone()))?
                    .compacted_awaiting_prompt
            });
            state.soft_compact = observation
                .compacted_from
                .as_ref()
                .and_then(|predecessor| {
                    self.map
                        .get(&(kind.clone(), predecessor.clone()))?
                        .soft_compact
                        .clone()
                })
                .map(|mark| SoftCompactMark {
                    compactions: None,
                    low_water_tokens: None,
                    low_water_pct: None,
                    ..mark
                });
        }
        let may_inherit_predecessor = state.predecessor_end_reason.is_none()
            && !state.is_provider_subagent()
            && state.ended_at.is_none()
            && state.pane.is_some()
            && prior.is_none_or(|prior| prior.agent_id.is_provisional() || prior.pane.is_none());
        if may_inherit_predecessor {
            let carried_ended = (!self.saw_session_rebirth)
                .then(|| {
                    state
                        .pane
                        .as_ref()
                        .map(|pane| carryover.ended_on_pane(&state.kind, &pane.pane_id))
                })
                .flatten()
                .unwrap_or(&[]);
            state.predecessor_end_reason = self.indexes.direct_predecessor_end_reason(
                &self.map,
                carried_ended,
                &self.identity,
                &state,
            );
        }
        inherit_compaction_registration(&self.map, &mut state);
        inherit_launch_identity(&self.map, &self.indexes, &mut state, stamp);
        self.insert(key, state);
    }

    fn adopt_provisional(
        &mut self,
        kind: &AgentKind,
        key: &(AgentKind, AgentSessionId),
        observation: &AgentLifecycleObservation,
        stamp: Option<EventStamp<'_>>,
    ) -> Option<Arc<AgentState>> {
        if let Some(stamp) = stamp {
            let provisional_key = self.stamped_provisional(kind, stamp)?;
            return self.retire_provisional(&provisional_key);
        }
        if let Some(provisional_key) = observation.agent_name.as_deref().and_then(|name| {
            self.identity
                .adoptable_owner_for_name(&self.map, kind, name, key)
        }) && self
            .map
            .get(&provisional_key)
            .is_none_or(|provisional| stamp_takes(None, provisional))
            && let Some(prior) = self.retire_provisional(&provisional_key)
        {
            return Some(prior);
        }
        let provisional_key = observation.pane_id.as_ref().and_then(|pane_id| {
            self.identity
                .adoptable_owner_for_pane(&self.map, kind, pane_id, key, |provisional| {
                    stamp_takes(None, provisional)
                })
        })?;
        self.retire_provisional(&provisional_key)
    }

    fn stamped_provisional(&self, kind: &AgentKind, stamp: EventStamp<'_>) -> Option<AgentKey> {
        self.map
            .iter()
            .find(|(owner, state)| {
                owner.0 == *kind && owner.1.is_provisional() && stamp_takes(Some(stamp), state)
            })
            .map(|(owner, _)| owner.clone())
    }

    fn release_stamped_provisional_for_existing(
        &mut self,
        kind: &AgentKind,
        key: &(AgentKind, AgentSessionId),
        observation: &AgentLifecycleObservation,
        stamp: Option<EventStamp<'_>>,
    ) {
        let Some(row) = self.map.get(key) else {
            return;
        };
        if row.is_provider_subagent() {
            return;
        }
        let continuation = stamp.filter(|stamp| {
            row.launch_id.as_ref() == Some(stamp.launch) && row.epoch < stamp.epoch
        });
        let provisional_key = if let Some(stamp) = continuation {
            self.stamped_provisional(kind, stamp)
        } else if row.pane.is_some() && row.ended_at.is_none() {
            None
        } else {
            observation.pane_id.as_ref().and_then(|pane_id| {
                self.identity.adoptable_owner_for_pane(
                    &self.map,
                    kind,
                    pane_id,
                    key,
                    |provisional| stamp_takes(stamp, provisional),
                )
            })
        };
        if let Some(provisional_key) = provisional_key {
            self.absorb_provisional(key, &provisional_key);
        }
    }

    fn absorb_provisional(&mut self, key: &AgentKey, provisional_key: &AgentKey) {
        if let Some(provisional) = self.retire_provisional(provisional_key)
            && let Some(existing) = self.map.get_mut(key)
        {
            let existing = agent_mut(existing);
            existing.epoch = existing.epoch.max(provisional.epoch);
            existing.launch_bound |= provisional.launch_bound;
            if let Some(launch_id) = &provisional.launch_id {
                existing.set_launch_id(launch_id.clone());
            }
            existing.record.clone_from(&provisional.record);
            existing.tier.clone_from(&provisional.tier);
            existing.middleware.clone_from(&provisional.middleware);
            existing.labels.clone_from(&provisional.labels);
            existing.mode = provisional.mode;
            existing.isolation = provisional.isolation;
            existing.effective_isolation = provisional
                .effective_isolation
                .or(existing.effective_isolation);
            if !provisional.report_to.is_launcher() {
                existing.report_to = provisional.report_to;
            }
            self.indexes.replace(key, existing);
        }
    }

    fn retire_provisional(&mut self, key: &AgentKey) -> Option<Arc<AgentState>> {
        let prior = self.map.remove(key);
        self.indexes.remove(key);
        self.identity.release_key(key);
        self.identity.consume_launch_key(key);
        prior
    }

    fn reduce_agent_launch(
        &mut self,
        event: &EventEnvelope,
        kind: &AgentKind,
        payload: &AgentLaunchPayload,
    ) {
        if !valid_agent_name(&payload.agent_name) {
            debug!(
                target: "rimz::agent::launch",
                event_id = %event.event_id,
                workspace = %event.workspace_id,
                kind = %kind,
                agent_name = %payload.agent_name,
                "agent.launched event with invalid name ignored",
            );
            return;
        }
        let key = (kind.clone(), payload.agent_id.clone());
        if self.identity.launch_consumed(&payload.agent_id) {
            return;
        }
        let launch = payload.launch_id.as_ref().unwrap_or(&payload.agent_id);
        let epoch = payload.launch.epoch.unwrap_or(0);
        if !payload.agent_id.is_provisional()
            && payload.state == AgentLaunchState::Bound
            && self.map.get(&key).is_some_and(|row| {
                row.launch_bound && row.launch_key() == launch && row.epoch >= epoch
            })
        {
            return;
        }
        if payload.agent_id.is_provisional()
            && (self.map.iter().any(|(row_key, row)| {
                row_key.0 == *kind
                    && *row_key != key
                    && row.launch_key() == launch
                    && row.epoch >= epoch
            }) || self
                .identity
                .owner_for_name(&payload.agent_name)
                .filter(|owner| owner.0 == *kind && *owner != key)
                .and_then(|owner| self.map.get(&owner))
                .is_some_and(|row| row.launch_key() != launch))
        {
            self.identity.consume_launch_key(&key);
            return;
        }
        if matches!(payload.state, AgentLaunchState::Failed)
            && !self.map.contains_key(&key)
            && self.identity.owner_for_name(&payload.agent_name).is_none()
        {
            return;
        }
        let prior = self.map.get(&key).map(Arc::as_ref);
        let card_identity =
            self.identity
                .assign_launch(kind, &payload.agent_id, payload, prior, &self.map);
        let state = assemble_launch_state(kind, event, payload, prior, card_identity);
        self.insert(key, state);
    }
}

fn quarantine_reason(
    observation: &AgentLifecycleObservation,
    prior: Option<&AgentState>,
) -> Option<&'static str> {
    if prior.is_some() {
        return None;
    }
    match &observation.signal {
        lifecycle::LifecycleSignal::Lost => {
            Some("lost marker for unknown session ignored by agent-state reducer")
        }
        lifecycle::LifecycleSignal::Compacting
        | lifecycle::LifecycleSignal::CompactionEnded { .. }
            if observation.compacted_from.is_none() =>
        {
            Some("compaction signal for unknown session ignored by agent-state reducer")
        }
        lifecycle::LifecycleSignal::SubagentStopped { .. }
            if non_empty_string(observation.parent_agent_id.as_deref()).is_some()
                && non_empty_string(observation.task.as_deref()).is_none() =>
        {
            Some("typeless SubagentStop for unknown child — ignored")
        }
        _ => None,
    }
}

pub(super) fn message_agent_key<'a>(
    agents: impl Iterator<Item = &'a AgentState> + Clone,
    payload: &MessageEventPayload,
) -> Option<(AgentKind, AgentSessionId)> {
    let compact_command = payload.body == MessageBody::Command
        && matches!(
            payload.status,
            MessageStatus::Sent | MessageStatus::Delivered
        );
    let soft_compact = match payload.soft_compact {
        Some(SoftCompactStep::WrapUp) => payload.status == MessageStatus::Sent,
        Some(SoftCompactStep::Continue) => {
            payload.status == MessageStatus::Queued || payload.status.is_terminal()
        }
        None => false,
    };
    let stall_interrupt = matches!(
        payload.sender,
        Some(MessageSender::Harness {
            notice: HarnessNotice::StallInterrupt
        })
    ) && ((payload.status == MessageStatus::Queued
        && payload.reason.is_none())
        || payload.status == MessageStatus::Sent
        || payload.status.is_terminal());
    if !compact_command && !soft_compact && !stall_interrupt {
        return None;
    }
    let mut agents = agents;
    let agent = agents
        .clone()
        .find(|agent| agent.kind == payload.kind && agent.agent_id == payload.agent_id)
        .or_else(|| {
            let agent_name = payload.agent_name.as_deref()?;
            agents.find(|agent| {
                agent.kind == payload.kind && agent.name.as_deref() == Some(agent_name)
            })
        })?;
    Some(row_key(agent))
}

fn stamp_reminder(agent: &mut AgentState, compactions: u32, rung: Option<u8>) {
    if compactions < agent.compaction_count {
        return;
    }
    let mark = agent.soft_compact.get_or_insert_default();
    if mark.compactions == Some(compactions) {
        mark.rung = mark.rung.max(rung);
    } else {
        mark.compactions = Some(compactions);
        mark.rung = rung;
    }
    mark.low_water_tokens = None;
    mark.low_water_pct = None;
}

fn stamp_message(
    agents: &mut BTreeMap<AgentKey, Arc<AgentState>>,
    method: MessageEventMethod,
    payload: &MessageEventPayload,
    timestamp: Timestamp,
) {
    let Some(key) = message_agent_key(agents.values().map(Arc::as_ref), payload) else {
        return;
    };
    let Some(agent) = agents.get_mut(&key) else {
        return;
    };
    let agent = agent_mut(agent);
    let enqueued = method == MessageEventMethod::Queued && payload.reason.is_none();
    match (payload.soft_compact, payload.status) {
        (Some(SoftCompactStep::WrapUp), MessageStatus::Sent) => {
            stamp_reminder(agent, agent.compaction_count, None);
        }
        (Some(SoftCompactStep::Continue), MessageStatus::Queued) if enqueued => {
            agent.soft_compact.get_or_insert_default().continue_owed = Some(OwedContinue {
                message_id: payload.message_id.clone(),
                queued_at: timestamp,
                past_stop: payload.past_stop,
            });
        }
        (Some(SoftCompactStep::Continue), status) if status.is_terminal() => {
            if let Some(mark) = &mut agent.soft_compact
                && mark
                    .continue_owed
                    .as_ref()
                    .is_some_and(|owed| owed.message_id == payload.message_id)
            {
                mark.continue_owed = None;
            }
        }
        _ => {}
    }
    if matches!(
        payload.sender,
        Some(MessageSender::Harness {
            notice: HarnessNotice::StallInterrupt
        })
    ) {
        match payload.status {
            MessageStatus::Queued if enqueued && agent.stall_interrupt.is_none() => {
                agent.stall_interrupt = Some(StallInterruptMark {
                    message_id: payload.message_id.clone(),
                    queued_at: timestamp,
                    typed_at: None,
                    settled_at: None,
                });
            }
            MessageStatus::Sent => {
                if let Some(mark) = &mut agent.stall_interrupt
                    && mark.message_id == payload.message_id
                    && mark.typed_at.is_none()
                {
                    mark.typed_at = Some(timestamp);
                }
            }
            status if status.is_terminal() => {
                if let Some(mark) = &mut agent.stall_interrupt
                    && mark.message_id == payload.message_id
                {
                    if mark.typed_at.is_some() || payload.key_pressed {
                        mark.settled_at.get_or_insert(timestamp);
                    } else {
                        agent.stall_interrupt = None;
                    }
                }
            }
            _ => {}
        }
    }
    if payload.body != MessageBody::Command {
        return;
    }
    if let Some(tokens) = payload.compacted_context_tokens {
        agent.last_compact_command_tokens = Some(tokens);
    }
    if payload.status == MessageStatus::Sent {
        agent.compacted_awaiting_prompt = Some(timestamp);
    }
}

fn carried_base(
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    prior: Option<&AgentState>,
    event_ts: Timestamp,
) -> AgentState {
    let mut state = AgentState::seed(kind.clone(), agent_id.clone(), AgentStatus::Idle, event_ts);
    if let Some(prior) = prior {
        state.launch_id = prior.launch_id.clone();
        state.prior_launch_ids.clone_from(&prior.prior_launch_ids);
        state.epoch = prior.epoch;
        state.launch_bound = prior.launch_bound;
        state
            .system_prompt_digest
            .clone_from(&prior.system_prompt_digest);
        state.launch_warnings.clone_from(&prior.launch_warnings);
        state.mode = prior.mode;
        state.isolation = prior.isolation;
        state.effective_isolation = prior.effective_isolation;
        state.launch_group = prior.launch_group.clone();
        state.launch_ordinal = prior.launch_ordinal;
        state.molted_from.clone_from(&prior.molted_from);
        state.pane = prior.pane.clone();
        state.runtime_owner = prior.runtime_owner.clone();
        state.parent_agent_id = prior.parent_agent_id.clone();
        state.parent_agent_kind = prior.parent_agent_kind.clone();
        state.subagent_outcome = prior.subagent_outcome;
        state.predecessor_end_reason = prior.predecessor_end_reason;
        state.launch_depth = prior.launch_depth;
        state.launched_by = prior.launched_by.clone();
        state.profile_scope = prior.profile_scope;
        state.task = prior.task.clone();
        state.first_prompt = prior.first_prompt.clone();
        state.prompt = prior.prompt.clone();
        state.prompt_wake_only = prior.prompt_wake_only;
        state.description = prior.description.clone();
        event::carry_lifetime_fields(&mut state, prior);
        state.origin = prior.origin;
        state.compacted_from = prior.compacted_from.clone();
        state.model = prior.model.clone();
        state.effort = prior.effort.clone();
        state.budget = prior.budget.clone();
        state.tune.clone_from(&prior.tune);
        state.usage = prior.usage.clone();
        state.usage_reading_at = prior.usage_reading_at;
        state.compaction_count = prior.compaction_count;
        state.compacted_at = prior.compacted_at;
        state.soft_compact = prior.soft_compact.clone();
        state.stall_interrupt = prior.stall_interrupt.clone();
        state.tool_calls = prior.tool_calls.clone();
        state.background_shells = prior.background_shells.clone();
        state.background_scripts = prior.background_scripts.clone();
        state.last_compact_command_tokens = prior.last_compact_command_tokens;
        state.pending_compaction_evidence = prior.pending_compaction_evidence;
        state.retired_reading = prior.retired_reading;
        state.retired_context_tokens = prior.retired_context_tokens;
        state.compacted_unmeasured = prior.compacted_unmeasured;
        state.compacted_awaiting_prompt = prior.compacted_awaiting_prompt;
        state.turn_started_at = prior.turn_started_at;
        state.user_turn_started_at = prior.user_turn_started_at;
        state.last_prompt_at = prior.last_prompt_at;
        state.keepalive_since = prior.keepalive_since;
        state.pinged_at = prior.pinged_at;
        state.ping_opened_at = prior.ping_opened_at;
        state.prior_turn = prior.prior_turn;
        state.registered_at = prior.registered_at.or(Some(event_ts));
        state.on_screen_at = prior.on_screen_at;
    }
    state
}

fn fold_launch_params(state: &mut AgentState, launch: &LaunchParams, registration: bool) {
    if let Some(automation) = &launch.automation {
        state.automation = Some(automation.clone());
    }
    if let Some(predecessor) = &launch.molted_from {
        state.molted_from = Some(predecessor.clone());
    }
    if let Some(record) = &launch.record {
        state.record = Some(record.clone());
    }
    if let Some(parent_agent_id) = &launch.parent_agent_id {
        state.parent_agent_id = Some(parent_agent_id.clone());
    }
    if let Some(parent_agent_kind) = &launch.parent_agent_kind {
        state.parent_agent_kind = Some(parent_agent_kind.clone());
    }
    if let Some(launch_depth) = launch.launch_depth {
        state.launch_depth = Some(launch_depth);
    }
    if let Some(launched_by) = &launch.launched_by {
        state.launched_by = Some(launched_by.as_ref().clone());
    }
    if !launch.report_to.is_launcher() {
        state.report_to = launch.report_to;
    }
    if let Some(profile) = &launch.profile {
        state.profile = Some(profile.clone());
    }
    if let Some(scope) = launch.profile_scope {
        state.profile_scope = Some(scope);
    }
    if let Some(login) = &launch.login {
        state.login = Some(login.clone());
    }
    if let Some(tier) = &launch.tier {
        state.tier = Some(tier.clone());
    }
    if let Some(middleware) = &launch.middleware {
        state.middleware = Some(middleware.clone());
    }
    if !launch.labels.is_empty() {
        state.labels.clone_from(&launch.labels);
    }
    if let Some(mode) = launch.mode {
        state.mode = Some(mode);
    }
    if let Some(isolation) = launch.isolation {
        state.isolation = Some(isolation);
    }
    if let Some(checkout) = &launch.checkout {
        state.checkout = Some(checkout.clone());
    }
    if !launch.add_dirs.is_empty() {
        state.add_dirs.clone_from(&launch.add_dirs);
    }
    state.untrusted_checkout |= launch.untrusted_checkout;
    if let Some(role) = &launch.role {
        state.role = Some(role.clone());
    }
    if let Some(team) = &launch.team {
        state.team = Some(team.clone());
    }
    if let Some(task) = &launch.loop_task {
        state.loop_task = Some(task.clone());
    }
    if !launch.loop_booked_by.is_empty() {
        state.loop_booked_by.clone_from(&launch.loop_booked_by);
    }
    if launch.loop_on.is_some() {
        state.loop_on = launch.loop_on;
    }
    if let Some(fire) = &launch.loop_fire {
        state.loop_fire = Some(fire.clone());
    }
    if let Some(launch_group) = &launch.launch_group {
        state.launch_group = Some(launch_group.clone());
    }
    if let Some(launch_ordinal) = launch.launch_ordinal {
        state.launch_ordinal = Some(launch_ordinal);
    }
    if state.lane.is_none()
        && !(registration && state.checkout.is_some())
        && let Some(lane) = &launch.lane
    {
        state.lane = Some(lane.clone());
    }
    if state.lane.is_none()
        && let Some(channel) = &launch.channel
    {
        state.channel = Some(channel.clone());
    }
    state.project_lane();
    if let Some(model) = &launch.model {
        state.model = Some(canonical_model(model));
    }
    if let Some(effort) = &launch.effort {
        state.effort = Some(effort.clone());
    }
    if let Some(budget) = &launch.budget {
        state.budget = Some(budget.clone());
    }
}

pub(in crate::store) fn adopts_root(
    event_name: Option<&str>,
    prior_parent: Option<&Option<AgentSessionId>>,
) -> bool {
    event_name == Some("SubagentAdopted") && prior_parent.is_some_and(Option::is_none)
}

pub(in crate::store) fn parent_after(
    prior_parent: Option<&Option<AgentSessionId>>,
    event_name: Option<&str>,
    event_parent: Option<AgentSessionId>,
) -> Option<AgentSessionId> {
    match prior_parent {
        Some(Some(parent)) => Some(parent.clone()),
        Some(None) if adopts_root(event_name, prior_parent) => event_parent,
        Some(None) => None,
        None => event_parent,
    }
}

fn strip_root_launch_identity(state: &mut AgentState) {
    state.launch_id = None;
    state.prior_launch_ids.clear();
    state.epoch = 0;
    state.launch_bound = false;
    state.system_prompt_digest = None;
    state.launch_warnings.clear();
    state.profile = None;
    state.profile_scope = None;
    state.login = None;
    state.tier = None;
    state.middleware = None;
    state.labels.clear();
    state.record = None;
    state.mode = None;
    state.isolation = None;
    state.effective_isolation = None;
    state.checkout = None;
    state.add_dirs.clear();
    state.untrusted_checkout = false;
    state.role = None;
    state.team = None;
    state.loop_task = None;
    state.loop_booked_by.clear();
    state.loop_on = None;
    state.loop_fire = None;
    state.tune = Default::default();
    state.automation = None;
    state.launch_group = None;
    state.launch_ordinal = None;
    state.molted_from = None;
    state.lane = None;
    state.channel = None;
    state.root_lane = false;
    state.launch_depth = None;
    state.launched_by = None;
    state.report_to = crate::agents::ReportTo::Launcher;
    state.task = None;
}

fn assemble_agent_state(
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    timestamp: Timestamp,
    payload: &AgentLifecyclePayload,
    prior: Option<&AgentState>,
) -> AgentState {
    let event_name = payload.event_name.as_deref();
    let observation = &payload.observation;
    let signal = &observation.signal;
    let mode = crate::store::message::transition_mode(observation);
    let snapshot = mode == TransitionMode::Snapshot;
    let transition = AgentState::transition(prior, signal, mode);
    if !snapshot
        && transition.ping.is_none()
        && transition.is_superseded_turn_report()
        && let Some(prior) = prior
    {
        let mut state = prior.clone();
        (
            state.started_turn_id,
            state.superseded_turn_id,
            state.closed_turn_id,
        ) = lifecycle::turn_ids_after(prior.turn_ids(), signal, false);
        return state;
    }
    let mut state = carried_base(kind, agent_id, prior, timestamp);
    let adopting_root = adopts_root(event_name, prior.map(|prior| &prior.parent_agent_id));
    if adopting_root {
        strip_root_launch_identity(&mut state);
    }
    fold_launch_params(&mut state, &observation.launch, true);
    state.resumed_at = (event_name == Some("rimz.agent-resumed")).then_some(timestamp);
    let ended_at = matches!(signal, lifecycle::LifecycleSignal::Ended).then_some(timestamp);
    let ends_session_shells = !snapshot
        && matches!(
            signal,
            lifecycle::LifecycleSignal::Ended
                | lifecycle::LifecycleSignal::Registered
                | lifecycle::LifecycleSignal::SubagentStopped { .. }
        );
    let linked_continuation = !snapshot
        && prior.is_none()
        && observation.compacted_from.is_some()
        && matches!(
            signal,
            lifecycle::LifecycleSignal::CompactionEnded { failed: false, .. }
        );
    let is_compacting_signal = matches!(signal, lifecycle::LifecycleSignal::Compacting);
    let is_turn_started_signal = matches!(signal, lifecycle::LifecycleSignal::TurnStarted { .. });
    let retires_usage = fold_lifecycle(&mut state, prior, timestamp, observation, mode, transition);
    if linked_continuation {
        state.compacted_at = Some(timestamp);
        state.compaction_retired = true;
    }
    if ended_at.is_some()
        && crate::store::session_death::reaped_end_rests_at_idle(
            event_name,
            prior.map(|prior| prior.status),
        )
    {
        state.status = AgentStatus::Idle;
    }
    state.finished_at = finish_clock(prior, state.status, state.phase, timestamp);
    state.kept_verdict = kept_verdict(prior, state.status);
    let default_window = crate::agents::spec_by_kind(kind.as_str())
        .and_then(|definition| definition.default_context_window);
    let mut carried_usage = prior.map(|prior| prior.usage.clone());
    let mut carried_reading_at = prior.and_then(|prior| prior.usage_reading_at);
    let prior_compacting = prior.is_some_and(|prior| prior.compacting_since.is_some());
    let prior_compacted_unmeasured = prior.is_some_and(|prior| prior.compacted_unmeasured);
    if !snapshot && transition.ping.is_none() {
        if is_compacting_signal && state.compacting_since.is_some() {
            if !prior_compacting {
                state.pending_compaction_evidence = observation
                    .compaction_evidence
                    .filter(|evidence| *evidence != RetiredReading::default());
            }
        } else if !retires_usage && is_turn_started_signal {
            state.pending_compaction_evidence = None;
        }
    }
    if retires_usage {
        let opener_evidence = state
            .pending_compaction_evidence
            .take()
            .filter(|evidence| *evidence != RetiredReading::default());
        let mut d_evidence = None;
        let mut prior_unmeasured_estimate = None;
        if let Some(carried) = &mut carried_usage {
            if let Some(reading) = carried.reading() {
                if reading.is_measured()
                    && (reading.call().is_some() || !prior_compacted_unmeasured)
                {
                    d_evidence = RetiredReading::from_reading(reading);
                } else {
                    prior_unmeasured_estimate = reading
                        .occupancy_tokens()
                        .and_then(RetiredReading::from_occupancy_tokens);
                }
            }
            carried.clear_reading();
        }
        carried_reading_at = Some(carried_reading_at.map_or(timestamp, |at| at.max(timestamp)));
        let sidecar_evidence = opener_evidence.or_else(|| {
            observation
                .compaction_evidence
                .filter(|evidence| *evidence != RetiredReading::default())
        });
        let legacy_close_evidence = observation
            .retired_context_tokens
            .and_then(RetiredReading::from_occupancy_tokens);
        let activated = if d_evidence.is_some() || sidecar_evidence.is_some() {
            RetiredReadings::from_pair(d_evidence, sidecar_evidence)
        } else if let Some(legacy) = legacy_close_evidence {
            RetiredReadings::from_pair(Some(legacy), None)
        } else {
            let prior_retired = state.effective_retired_reading();
            if prior_retired != RetiredReadings::default() {
                prior_retired
            } else {
                RetiredReadings::from_pair(prior_unmeasured_estimate, None)
            }
        };
        state.retired_reading = activated;
        state.retired_context_tokens = activated.first_occupancy_tokens();
    }
    let mut observed_usage = observation.usage.clone();
    if carried_reading_at.is_some_and(|at| timestamp < at) {
        observed_usage.clear_reading();
        observed_usage.context_window = None;
        observed_usage.context_capacity = None;
    }
    let retired = state.effective_retired_reading();
    if let Some(reading) = observed_usage.reading() {
        match retired.filter_reading(reading) {
            None => observed_usage.clear_reading(),
            Some(filtered) if filtered != reading => {
                observed_usage.write_reading(filtered);
            }
            Some(_) => {}
        }
    }
    state.compacted_unmeasured |= retires_usage || linked_continuation;
    if state.compacted_unmeasured
        && observed_usage
            .reading()
            .is_some_and(|reading| !reading.is_nonzero())
    {
        observed_usage.clear_reading();
    }
    if let Some(mark) = &mut state.soft_compact
        && mark.compactions.is_some()
    {
        let reading = observed_usage.reading();
        let window = reading.and_then(|reading| {
            let positive = |window: Option<u64>| window.filter(|window| *window > 0);
            if reading.occupancy_tokens().is_some() {
                positive(observed_usage.context_window)
                    .or_else(|| {
                        carried_usage
                            .as_ref()
                            .and_then(|usage| positive(usage.context_window))
                    })
                    .or_else(|| positive(default_window))
            } else {
                positive(observed_usage.context_window)
            }
        });
        let fill = reading.map(|reading| ContextFill::from_reading(reading, window));
        if let Some(tokens) = fill.and_then(ContextFill::tokens) {
            mark.low_water_tokens =
                Some(mark.low_water_tokens.map_or(tokens, |low| low.min(tokens)));
        }
        if let Some(pct) = fill.and_then(ContextFill::display_percent) {
            mark.low_water_pct = Some(mark.low_water_pct.map_or(pct, |low| low.min(pct)));
        }
    }
    if observed_usage
        .reading()
        .is_some_and(|reading| reading.is_measured() && reading.call().is_some())
    {
        state.compacted_unmeasured = false;
    }
    let incoming_updates_reading =
        observed_usage.reading().is_some() || observed_usage.is_reading_cleared();
    let usage = observed_usage.merge(carried_usage.as_ref(), default_window);
    state.usage_reading_at = if incoming_updates_reading {
        Some(timestamp)
    } else {
        carried_reading_at
    };
    let parent_agent_id = parent_after(
        prior.map(|prior| &prior.parent_agent_id),
        event_name,
        non_empty_string(observation.parent_agent_id.as_deref()).map(AgentSessionId::from),
    );
    let worktree = worktree_projection(observation, prior, event_name);
    let runtime_owner = runtime_projection(observation, prior, agent_id);
    state.ended_at = ended_at;
    state.end_reason = ended_at.and_then(|_| {
        observation.end_reason.or_else(|| {
            prior
                .filter(|prior| prior.ended_at.is_some())
                .and_then(|prior| prior.end_reason)
        })
    });
    state.pane = pane_projection(observation, prior);
    state.runtime_owner = runtime_owner;
    if observation.on_screen == Some(true) {
        state.on_screen_at = Some(timestamp);
    } else if prior
        .is_some_and(|prior| !crate::store::session_death::same_agent_instance(prior, &state))
    {
        state.on_screen_at = None;
    }
    state.parent_agent_id = parent_agent_id;
    state.worktree_path = worktree.path;
    if let Some(branch) = worktree.observed_branch {
        state.worktree_branches.insert(branch.clone());
        state.worktree_branch = Some(branch);
    }
    if adopting_root || (!state.ping_turn && transition.ping.is_none()) {
        let provider_subagent = state.parent_agent_id.is_some()
            && (adopting_root || prior.is_none_or(|prior| prior.launch_depth.is_none()));
        state.task = task_projection(
            observation,
            (!adopting_root).then_some(prior).flatten(),
            provider_subagent,
        );
    }
    if let Some(prompt) = observation.prompt.as_deref()
        && !state.ping_turn
    {
        state.observe_prompt(prompt, crate::store::message::prompt_is_wake_only(prompt));
    }
    if let Some(description) = &observation.description {
        state.description = Some(description.clone());
    }
    if let Some(transcript_path) = &observation.transcript_path {
        state.transcript_path = Some(transcript_path.clone());
    }
    if let Some(origin) = observation.origin {
        state.origin = Some(origin);
    }
    if let Some(account_key) = &observation.account_key {
        state.account_key = Some(account_key.clone());
    }
    if let Some(compacted_from) = &observation.compacted_from {
        state.compacted_from = Some(compacted_from.clone());
    }
    state.usage = usage;
    if ends_session_shells {
        state.background_shells.clear();
        state.background_scripts.clear();
    }
    if !snapshot && let Some(report) = &observation.background_shells {
        report.apply(&mut state.background_shells);
    }
    if !snapshot && let Some(report) = &observation.background_scripts {
        report.apply(&mut state.background_scripts);
    }
    if !snapshot
        && observation.script_ask
        && let Some(key) = state
            .open_ask
            .as_ref()
            .and_then(|ask| ask.native_key.as_ref())
    {
        for script in &mut state.background_scripts {
            script.held_by = Some(key.clone());
        }
    }
    state.trim_ended_text();
    state
}

fn inherit_compaction_registration(
    map: &BTreeMap<(AgentKind, AgentSessionId), Arc<AgentState>>,
    continuation: &mut AgentState,
) {
    let Some(compacted_from) = continuation.compacted_from.as_ref() else {
        return;
    };
    let predecessor_key = (continuation.kind.clone(), compacted_from.clone());
    let Some(predecessor) = map.get(&predecessor_key) else {
        return;
    };
    continuation.last_prompt_at = continuation.last_prompt_at.max(predecessor.last_prompt_at);
    let Some(predecessor_registered_at) = predecessor.registered_at else {
        return;
    };
    if continuation
        .registered_at
        .is_some_and(|registered_at| predecessor_registered_at < registered_at)
    {
        continuation.registered_at = Some(predecessor_registered_at);
    }
}

fn inherit_launch_identity(
    map: &BTreeMap<AgentKey, Arc<AgentState>>,
    indexes: &RowIndexes,
    successor: &mut AgentState,
    stamp: Option<EventStamp<'_>>,
) {
    if successor.launch_id.is_some() {
        return;
    }
    let Some((predecessor, latest)) = indexes.predecessors(map, successor) else {
        return;
    };
    let launch = predecessor.launch_key();
    if *launch == successor.agent_id
        || (predecessor.launch_id.is_none()
            && (stamp.is_some_and(|stamp| stamp.launch != launch)
                || (successor.registered_at.is_none(), successor.registered_at)
                    < (
                        predecessor.registered_at.is_none(),
                        predecessor.registered_at,
                    )))
    {
        return;
    }

    successor.launch_id = Some(launch.clone());
    successor
        .prior_launch_ids
        .clone_from(&predecessor.prior_launch_ids);
    successor.epoch = predecessor.epoch;
    successor.launch_bound |= predecessor.launch_bound;
    successor
        .launch_warnings
        .clone_from(&predecessor.launch_warnings);
    successor.profile.clone_from(&predecessor.profile);
    successor.profile_scope = predecessor.profile_scope;
    successor.login.clone_from(&predecessor.login);
    successor.tier.clone_from(&predecessor.tier);
    successor.middleware.clone_from(&predecessor.middleware);
    successor.labels.clone_from(&predecessor.labels);
    successor.record.clone_from(&predecessor.record);
    successor.mode = predecessor.mode;
    successor.isolation = predecessor.isolation;
    successor.checkout.clone_from(&predecessor.checkout);
    successor.add_dirs.clone_from(&predecessor.add_dirs);
    successor.untrusted_checkout = predecessor.untrusted_checkout;
    successor.effective_isolation = predecessor.effective_isolation;
    successor.role.clone_from(&predecessor.role);
    successor.team.clone_from(&predecessor.team);
    successor.loop_task.clone_from(&predecessor.loop_task);
    successor
        .loop_booked_by
        .clone_from(&predecessor.loop_booked_by);
    successor.loop_on = predecessor.loop_on;
    successor.loop_fire.clone_from(&predecessor.loop_fire);
    successor.tune.clone_from(&latest.tune);
    successor.automation.clone_from(&predecessor.automation);
    successor.launch_group.clone_from(&predecessor.launch_group);
    successor.launch_ordinal = predecessor.launch_ordinal;
    successor.molted_from.clone_from(&predecessor.molted_from);
    successor.lane = match &predecessor.lane {
        Some(lane) => Some(lane.clone()),
        None if predecessor.checkout.is_some() => None,
        None => successor.lane.take(),
    };
    successor.channel.clone_from(&predecessor.channel);
    successor.project_lane();
    successor.launch_depth = predecessor.launch_depth;
    successor.launched_by.clone_from(&predecessor.launched_by);
    successor.report_to = predecessor.report_to;
    successor
        .parent_agent_id
        .clone_from(&predecessor.parent_agent_id);
    successor
        .parent_agent_kind
        .clone_from(&predecessor.parent_agent_kind);
}

fn finish_clock(
    prior: Option<&AgentState>,
    status: AgentStatus,
    phase: lifecycle::TurnPhase,
    at: Timestamp,
) -> Option<Timestamp> {
    let rests_on_verdict = matches!(status, AgentStatus::Success | AgentStatus::Failed)
        || (status == AgentStatus::Running && phase == lifecycle::TurnPhase::Parked);
    rests_on_verdict.then(|| prior.and_then(|prior| prior.finished_at).unwrap_or(at))
}

fn kept_verdict(prior: Option<&AgentState>, status: AgentStatus) -> Option<KeptVerdict> {
    let prior = prior.filter(|_| status == AgentStatus::Idle)?;
    match prior.status {
        AgentStatus::Idle => prior.kept_verdict,
        AgentStatus::Success | AgentStatus::Failed => Some(KeptVerdict {
            status: prior.status,
            finished_at: prior.finished_at,
        }),
        _ => None,
    }
}

fn assemble_launch_state(
    kind: &AgentKind,
    event: &EventEnvelope,
    payload: &AgentLaunchPayload,
    prior: Option<&AgentState>,
    card_identity: CardIdentity,
) -> AgentState {
    let mut state = carried_base(kind, &payload.agent_id, prior, event.timestamp);
    if let Some(digest) = &payload.system_prompt_digest {
        state.system_prompt_digest = Some(digest.clone());
    }
    if let Some(launch_id) = &payload.launch_id {
        state.set_launch_id(launch_id.clone());
    }
    if let Some(epoch) = payload.launch.epoch {
        state.epoch = epoch;
    }
    state.launch_bound |= payload.state == AgentLaunchState::Bound;
    fold_launch_params(&mut state, &payload.launch, false);
    state.mode = payload.launch.mode;
    if let Some(pane_id) = &payload.pane_id {
        state.pane = Some(PaneRef::from_id(pane_id.clone()));
    }
    if let Some(runtime_owner) = &payload.runtime_owner {
        state.runtime_owner = Some(runtime_owner.clone());
    }
    if let Some(prompt) = payload.prompt.as_deref() {
        state.observe_prompt(prompt, crate::store::message::prompt_is_wake_only(prompt));
    }
    let (status, phase) = match payload.state {
        AgentLaunchState::Failed => (AgentStatus::Failed, lifecycle::TurnPhase::Idle),
        AgentLaunchState::Starting | AgentLaunchState::Bound => {
            if payload.prompt.is_some() {
                (AgentStatus::Running, lifecycle::TurnPhase::Reasoning)
            } else {
                (AgentStatus::Idle, lifecycle::TurnPhase::Idle)
            }
        }
    };
    state.name = Some(card_identity.name);
    state.name_explicit = card_identity.name_explicit;
    state.kind_ordinal = Some(card_identity.kind_ordinal);
    state.task = state.prompt.clone();
    if let Some(description) = &payload.description {
        state.description = Some(description.clone());
    }
    if let Some(worktree_path) = &payload.worktree_path {
        state.worktree_path = Some(worktree_path.clone());
    }
    if let Some(worktree_branch) = &payload.worktree_branch {
        state.worktree_branch = Some(worktree_branch.clone());
        if !worktree_branch.is_empty() {
            state.worktree_branches.insert(worktree_branch.clone());
        }
    }
    state.status = status;
    state.finished_at = finish_clock(prior, status, phase, event.timestamp);
    state.kept_verdict = kept_verdict(prior, status);
    state.phase = phase;
    if status == AgentStatus::Running {
        state.prior_turn = prior.and_then(AgentState::prior_turn_for_next);
        state.turn_started_at = Some(event.timestamp);
        state.user_turn_started_at = Some(event.timestamp);
        state.keepalive_since = None;
    }
    if prior.is_some_and(|prior| !crate::store::session_death::same_agent_instance(prior, &state)) {
        state.on_screen_at = None;
    }
    state
}

fn clear_owed_continue(state: &mut AgentState) {
    if let Some(mark) = &mut state.soft_compact {
        mark.continue_owed = None;
    }
}

pub(in crate::store) fn compaction_retires_usage(
    kind: &str,
    prior: Option<&AgentState>,
    signal: &lifecycle::LifecycleSignal,
    mode: TransitionMode,
    transition: Transition,
) -> bool {
    let Some(prior) = prior else {
        return false;
    };
    if transition.ping.is_some() || mode == TransitionMode::Snapshot {
        return false;
    }
    let is_compaction_ended = matches!(signal, lifecycle::LifecycleSignal::CompactionEnded { .. });
    if !transition.compaction_closed && !is_compaction_ended {
        return false;
    }
    if !prior.compaction_retired
        && matches!(
            signal,
            lifecycle::LifecycleSignal::CompactionEnded {
                failed: false,
                echo: false,
                ..
            }
        )
    {
        return true;
    }
    if !transition.compaction_closed {
        return false;
    }
    let native = crate::agents::spec_by_kind(kind)
        .is_some_and(|spec| spec.capabilities.native_signals.compaction_ended);
    if native {
        return false;
    }
    !matches!(
        signal,
        lifecycle::LifecycleSignal::CompactionEnded { failed: true, .. }
            | lifecycle::LifecycleSignal::CompactionEnded { echo: true, .. }
    )
}

fn fold_lifecycle(
    state: &mut AgentState,
    prior: Option<&AgentState>,
    timestamp: Timestamp,
    observation: &AgentLifecycleObservation,
    mode: TransitionMode,
    transition: Transition,
) -> bool {
    let signal = &observation.signal;
    let prompt = observation.prompt.as_deref();
    let turn_ids = prior.map(AgentState::turn_ids).unwrap_or_default();
    let Transition {
        next,
        kind,
        compaction_closed,
        opened_turn,
        ping,
        ..
    } = transition;
    if let (Some(edge), Some(prior)) = (ping, prior) {
        carry_across_ping(state, prior, timestamp, edge);
        return false;
    }
    state.status = next.status;
    state.phase = next.phase;
    if mode == TransitionMode::Snapshot {
        if let Some(prior) = prior {
            state.registered_at = prior.registered_at;
            state.turn_ended_at = prior.turn_ended_at;
            state.last_tool_at = prior.last_tool_at;
            state.started_turn_id.clone_from(&prior.started_turn_id);
            state
                .superseded_turn_id
                .clone_from(&prior.superseded_turn_id);
            state.closed_turn_id.clone_from(&prior.closed_turn_id);
            state.compacting_since = prior.compacting_since;
            state.compaction_retired = prior.compaction_retired;
            state.ping_turn = prior.ping_turn;
        }
        state.subagent_outcome = if opened_turn {
            None
        } else {
            prior.and_then(|prior| prior.subagent_outcome)
        };
        if opened_turn {
            state.prior_turn = prior.and_then(AgentState::prior_turn_for_next);
            state.turn_started_at = Some(timestamp);
        }
        return false;
    }
    state.subagent_outcome = match signal {
        lifecycle::LifecycleSignal::SubagentStopped { .. } => {
            if matches!(kind, lifecycle::TransitionKind::Ignored { .. }) {
                prior.and_then(|prior| prior.subagent_outcome)
            } else if observation.subagent_outcome.is_some() {
                observation.subagent_outcome
            } else if prior.is_some_and(|prior| {
                matches!(prior.status, AgentStatus::Success | AgentStatus::Failed)
            }) {
                prior.and_then(|prior| prior.subagent_outcome)
            } else {
                None
            }
        }
        _ if opened_turn || !matches!(next.status, AgentStatus::Success | AgentStatus::Failed) => {
            None
        }
        _ => prior.and_then(|prior| prior.subagent_outcome),
    };
    state.compacting_since = next.compacting.then_some(timestamp);
    let completed_compaction =
        compaction_retires_usage(state.kind.as_str(), prior, signal, mode, transition);
    state.compaction_count += u32::from(completed_compaction);
    match signal {
        lifecycle::LifecycleSignal::Registered => {
            state.soft_compact = None;
            state.stall_interrupt = None;
        }
        lifecycle::LifecycleSignal::TurnInterrupted { .. } => clear_owed_continue(state),
        _ => {}
    }
    match signal {
        lifecycle::LifecycleSignal::CompactionEnded {
            auto,
            failed: false,
            ..
        } if *auto == Some(false)
            || (!matches!(next.status, AgentStatus::Running | AgentStatus::Waiting)
                && (auto.is_some() || compaction_closed || completed_compaction)) =>
        {
            state.compacted_awaiting_prompt = Some(timestamp);
        }
        lifecycle::LifecycleSignal::CompactionEnded {
            auto: Some(true),
            failed: false,
            echo: false,
        } if matches!(next.status, AgentStatus::Running | AgentStatus::Waiting)
            && next.phase != lifecycle::TurnPhase::Parked =>
        {
            state.compacted_awaiting_prompt = None;
        }
        lifecycle::LifecycleSignal::TurnStarted { .. } => state.compacted_awaiting_prompt = None,
        _ => {}
    }
    if let lifecycle::LifecycleSignal::ToolUsed {
        name: Some(name), ..
    } = signal
    {
        let name = name.trim();
        if !name.is_empty() {
            let total = state.tool_calls.entry(name.to_owned()).or_default();
            *total = total.saturating_add(1);
        }
    }
    let resets_context = prior.is_some_and(|prior| prior.turn_started_at.is_some())
        && !matches!(next.status, AgentStatus::Running | AgentStatus::Waiting)
        && (matches!(signal, lifecycle::LifecycleSignal::Registered)
            || (completed_compaction
                && matches!(signal, lifecycle::LifecycleSignal::CompactionEnded { .. })));
    if opened_turn || resets_context {
        state.turn_started_at = Some(timestamp);
    }
    if resets_context {
        state.prior_turn = None;
    } else if opened_turn {
        state.prior_turn = prior.and_then(AgentState::prior_turn_for_next);
    }
    let closes_request = (!matches!(kind, lifecycle::TransitionKind::Ignored { .. })
        && matches!(
            signal,
            lifecycle::LifecycleSignal::TurnEnded { .. }
                | lifecycle::LifecycleSignal::TurnInterrupted { .. }
        ))
        || (completed_compaction
            && matches!(signal, lifecycle::LifecycleSignal::CompactionEnded { .. }));
    state.turn_ended_at = if closes_request {
        Some(timestamp)
    } else {
        prior.and_then(|p| p.turn_ended_at)
    };
    state.ping_turn = prior.is_some_and(|prior| prior.ping_turn)
        && matches!(kind, lifecycle::TransitionKind::Ignored { .. });
    let harness_prompt = matches!(signal, lifecycle::LifecycleSignal::TurnStarted { .. })
        && prompt.is_some_and(crate::store::message::prompt_is_harness_delivered);
    if (opened_turn && !harness_prompt) || resets_context {
        state.user_turn_started_at = Some(timestamp);
    }
    let turn_started = matches!(signal, lifecycle::LifecycleSignal::TurnStarted { .. });
    let keepalive_turn = turn_started && mode == TransitionMode::KeepaliveEdge;
    if turn_started && !keepalive_turn {
        state.last_prompt_at = Some(timestamp);
    }
    let compacted_since = state
        .compacted_at
        .max(prior.and_then(|prior| prior.compacted_awaiting_prompt));
    let compacted_since_owed = state
        .soft_compact
        .as_ref()
        .and_then(|mark| mark.continue_owed.as_ref())
        .zip(compacted_since)
        .is_some_and(|(owed, compacted_at)| compacted_at > owed.queued_at);
    if turn_started
        && !keepalive_turn
        && (!harness_prompt || compacted_since_owed)
        && !matches!(kind, lifecycle::TransitionKind::Ignored { .. })
    {
        clear_owed_continue(state);
    }
    if turn_started
        && !matches!(kind, lifecycle::TransitionKind::Ignored { .. })
        && prompt.is_some_and(crate::store::message::prompt_rearms_stall_interrupt)
    {
        state.stall_interrupt = None;
    }
    if resets_context || ((opened_turn || turn_started) && !keepalive_turn) {
        state.keepalive_since = None;
    } else if opened_turn {
        state.keepalive_since = Some(
            prior
                .and_then(|prior| prior.keepalive_since.or(prior.last_request_at()))
                .unwrap_or(timestamp),
        );
    }
    state.waiting_since = if matches!(signal, lifecycle::LifecycleSignal::AwaitingInput { .. }) {
        Some(timestamp)
    } else if next.status == AgentStatus::Waiting {
        prior.and_then(|p| p.waiting_since)
    } else {
        None
    };
    state.open_ask = match signal {
        lifecycle::LifecycleSignal::AwaitingInput {
            kind,
            ask_id: Some(id),
            detail,
            extra_questions,
            native_key,
            granted_mode,
            permission_tool,
            plan_excerpt,
        } => Some(crate::agents::OpenAsk {
            extra_questions: *extra_questions,
            id: id.clone(),
            kind: *kind,
            detail: detail.clone(),
            native_key: native_key.clone(),
            granted_mode: *granted_mode,
            permission_tool: permission_tool.clone(),
            plan_excerpt: plan_excerpt.clone(),
            since: timestamp,
        }),
        lifecycle::LifecycleSignal::AwaitingInput { ask_id: None, .. } => None,
        _ if next.status == AgentStatus::Waiting => prior.and_then(|p| p.open_ask.clone()),
        _ => None,
    };
    state.queued_asks = prior
        .map(|state| state.queued_asks.clone())
        .unwrap_or_default();
    if let Some(edit) = observation.ask_queue.as_ref() {
        if edit.clear_all {
            state.queued_asks.clear();
        }
        state.queued_asks.retain(|ask| {
            !edit
                .answered
                .iter()
                .any(|answer| answer.native_key == ask.native_key)
        });
        for question in &edit.queued {
            let Some(id) = &question.ask_id else { continue };
            if state
                .queued_asks
                .iter()
                .any(|ask| ask.native_key == question.native_key)
            {
                continue;
            }
            state.queued_asks.push(crate::agents::QueuedAsk {
                id: id.clone(),
                detail: question.detail.clone(),
                native_key: question.native_key.clone(),
                since: timestamp,
            });
        }
    }
    if !matches!(next.status, AgentStatus::Running | AgentStatus::Waiting) {
        state.queued_asks.clear();
    }
    (
        state.started_turn_id,
        state.superseded_turn_id,
        state.closed_turn_id,
    ) = lifecycle::turn_ids_after(turn_ids, signal, opened_turn);
    let already_retired = prior.is_some_and(|prior| prior.compaction_retired);
    state.compaction_retired = completed_compaction
        || (already_retired
            && matches!(signal, lifecycle::LifecycleSignal::CompactionEnded { .. }));
    if completed_compaction {
        state.compacted_at = Some(timestamp);
        let automatic = matches!(
            signal,
            lifecycle::LifecycleSignal::CompactionEnded { auto, .. } if *auto != Some(false)
        );
        if automatic && matches!(next.status, AgentStatus::Running | AgentStatus::Waiting) {
            clear_owed_continue(state);
        }
    }
    completed_compaction
}

fn carry_across_ping(
    state: &mut AgentState,
    prior: &AgentState,
    timestamp: Timestamp,
    edge: lifecycle::PingEdge,
) {
    state.ping_turn = edge != lifecycle::PingEdge::Close;
    state.pinged_at = if edge == lifecycle::PingEdge::Close {
        Some(timestamp)
    } else {
        prior.pinged_at
    };
    if edge == lifecycle::PingEdge::Open {
        state.keepalive_since = prior.keepalive_since.or(prior.last_request_at());
        state.ping_opened_at = Some(timestamp);
    } else {
        state.ping_opened_at = prior.ping_opened_at;
    }
    state.status = prior.status;
    state.phase = prior.phase;
    state.end_reason = prior.end_reason;
    state.predecessor_end_reason = prior.predecessor_end_reason;
    state.subagent_outcome = prior.subagent_outcome;
    state.last_activity = prior.last_activity;
    state.compacting_since = prior.compacting_since;
    state.compacted_awaiting_prompt = prior.compacted_awaiting_prompt;
    state.turn_started_at = prior.turn_started_at;
    state.turn_ended_at = prior.turn_ended_at;
    state.user_turn_started_at = prior.user_turn_started_at;
    state.last_prompt_at = prior.last_prompt_at;
    state.waiting_since = prior.waiting_since;
    state.open_ask.clone_from(&prior.open_ask);
    state.queued_asks.clone_from(&prior.queued_asks);
    state.started_turn_id.clone_from(&prior.started_turn_id);
    state
        .superseded_turn_id
        .clone_from(&prior.superseded_turn_id);
    state.closed_turn_id.clone_from(&prior.closed_turn_id);
    state.compaction_retired = prior.compaction_retired;
}

struct WorktreeProjection {
    path: Option<String>,
    observed_branch: Option<String>,
}

fn worktree_projection(
    observation: &AgentLifecycleObservation,
    prior: Option<&AgentState>,
    event_name: Option<&str>,
) -> WorktreeProjection {
    let event_path = observation.worktree_path.clone();
    let prior_path = prior.and_then(|p| p.worktree_path.clone());
    let event_first = observation.signal.establishes_identity() || event_name.is_none();
    let path = if event_first {
        event_path.or(prior_path)
    } else {
        prior_path.or(event_path)
    };
    let observed_branch = observation.worktree_branch.as_ref().filter(|branch| {
        !branch.is_empty()
            && observation
                .worktree_path
                .as_ref()
                .is_none_or(|event_path| Some(event_path) == path.as_ref())
    });
    WorktreeProjection {
        path,
        observed_branch: observed_branch.cloned(),
    }
}

fn runtime_projection(
    observation: &AgentLifecycleObservation,
    prior: Option<&AgentState>,
    agent_id: &AgentSessionId,
) -> Option<RuntimeOwner> {
    let event_owner = observation.runtime_owner.clone().or_else(|| {
        observation.agent_pid.map(|pid| {
            RuntimeOwner::new(
                RuntimeOwnerKind::Agent,
                agent_id.to_string(),
                pid,
                observation.agent_process_start.clone(),
            )
        })
    });
    let prior_owner = prior.and_then(|p| p.runtime_owner.clone());
    match (event_owner, prior_owner) {
        (Some(event), Some(prior))
            if event.kind == RuntimeOwnerKind::Daemon
                && prior.kind == RuntimeOwnerKind::Agent
                && prior.subject_id == agent_id.as_str() =>
        {
            Some(prior)
        }
        (Some(event), _) => Some(event),
        (None, prior) => prior,
    }
}

fn task_projection(
    observation: &AgentLifecycleObservation,
    prior: Option<&AgentState>,
    is_subagent: bool,
) -> Option<String> {
    let event_task = non_empty_string(observation.task.as_deref());
    if is_subagent {
        event_task.or_else(|| prior.and_then(|p| p.task.clone()))
    } else {
        event_task
    }
}

fn pane_projection(
    observation: &AgentLifecycleObservation,
    prior: Option<&AgentState>,
) -> Option<PaneRef> {
    let observation_pane = observation
        .pane_stamp
        .clone()
        .or_else(|| observation.pane_id.clone().map(PaneRef::from_id));
    match (observation_pane, prior.and_then(|p| p.pane.clone())) {
        (Some(observed), Some(prior))
            if observed.pane_id == prior.pane_id && observed.pane_pid.is_none() =>
        {
            Some(prior)
        }
        (Some(observed), _) => Some(observed),
        (None, prior) => prior,
    }
}

fn non_empty_string(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests;
