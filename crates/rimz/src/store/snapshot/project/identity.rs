//! Stable card identity allocation across launches, lifecycle observations,
//! incremental folds, and log rotation.

use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::AgentKey;
use crate::agents::petname::valid_agent_name;
use crate::agents::{AgentLifecycleObservation, AgentState};
use crate::ids::{AgentKind, AgentSessionId, PaneId};
use crate::store::event::AgentLaunchPayload;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct AgentIdentityState {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) names: BTreeMap<String, (AgentKind, AgentSessionId)>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) next_ordinal: BTreeMap<AgentKind, u32>,
    /// Provisional launch keys a session took over since the last rotation:
    /// a later launch event for one is ignored, and its carryover row hidden.
    /// Rotation staging clears the set with the rows it names.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) consumed_launches: BTreeSet<AgentSessionId>,
    /// Ephemeral side-conversation ids, one per `/btw`, kept for the log's life
    /// and not pruned.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) side_sessions: BTreeSet<AgentSessionId>,
}

impl AgentIdentityState {
    fn raise_next_ordinal(&mut self, kind: &AgentKind, ordinal: u32) {
        let next_value = ordinal.saturating_add(1);
        self.next_ordinal
            .entry(kind.clone())
            .and_modify(|next| *next = (*next).max(next_value))
            .or_insert(next_value);
    }

    pub(crate) fn with_agent_ordinals(mut self, agents: &[AgentState]) -> Self {
        for agent in agents {
            if let Some(ordinal) = agent.kind_ordinal {
                self.raise_next_ordinal(&agent.kind, ordinal);
            }
        }
        self
    }

    pub(crate) fn is_side_session(&self, agent_id: &AgentSessionId) -> bool {
        self.side_sessions.contains(agent_id)
    }

    /// Whether the fold retired this provisional launch key into a session.
    pub(crate) fn launch_consumed(&self, agent_id: &AgentSessionId) -> bool {
        self.consumed_launches.contains(agent_id)
    }

    pub(crate) fn without_consumed_launches(mut self) -> Self {
        self.consumed_launches.clear();
        self
    }
}

pub(crate) fn backfill_agent_identities(
    agents: &mut [Arc<AgentState>],
    state: AgentIdentityState,
) -> AgentIdentityState {
    // The last row for a key is its lookup target, and an assigned row becomes
    // the target for its key's later rows.
    let mut index_by_key: BTreeMap<(AgentKind, AgentSessionId), usize> = agents
        .iter()
        .enumerate()
        .map(|(index, agent)| (super::row_key(agent), index))
        .collect();
    let mut allocator = CardIdentityAllocator::from_map_and_state(
        &index_by_key
            .iter()
            .map(|(key, &index)| (key.clone(), agents[index].as_ref()))
            .collect(),
        state,
    );
    let mut order: Vec<_> = agents
        .iter()
        .enumerate()
        .map(|(index, agent)| (agent.kind.clone(), agent.agent_id.clone(), index))
        .collect();
    order.sort_by(|left, right| (&left.0, &left.1).cmp(&(&right.0, &right.1)));

    for (kind, agent_id, index) in order {
        if has_card_identity(&agents[index]) {
            continue;
        }
        let key = (kind, agent_id);
        let prior = index_by_key.get(&key).map(|&prior| agents[prior].as_ref());
        let identity = allocator.assign_existing(&key.0, &key.1, prior, |owner| {
            index_by_key.get(owner).map(|&index| agents[index].as_ref())
        });
        let agent = super::agent_mut(&mut agents[index]);
        agent.name_explicit = identity.name_explicit;
        agent.name = Some(identity.name);
        agent.kind_ordinal = Some(identity.kind_ordinal);
        index_by_key.insert(key, index);
    }
    allocator.into_state()
}

fn has_card_identity(agent: &AgentState) -> bool {
    agent.name.as_deref().is_some_and(valid_agent_name) && agent.kind_ordinal.is_some()
}

/// The launch and epoch a name claim speaks for. A row of the launch that
/// owns a name may use it; it takes the claim only from an owner at its own
/// epoch or lower, so a replaced session's late event never moves the claim
/// back from the session that holds the agent.
#[derive(Clone, Copy, Debug)]
struct Claimant<'a> {
    launch: &'a AgentSessionId,
    epoch: u32,
}

impl<'a> Claimant<'a> {
    fn of(row: &'a AgentState) -> Self {
        Self {
            launch: row.launch_key(),
            epoch: row.epoch,
        }
    }
}

enum NameClaim {
    Take,
    Share,
    Taken,
}

#[derive(Clone, Debug)]
pub(super) struct CardIdentity {
    pub(super) name: String,
    pub(super) name_explicit: bool,
    pub(super) kind_ordinal: u32,
}

#[derive(Default)]
pub(super) struct CardIdentityAllocator {
    state: AgentIdentityState,
    ordinals: BTreeMap<(AgentKind, u32), AgentSessionId>,
}

impl CardIdentityAllocator {
    pub(super) fn from_map_and_state<Row: Borrow<AgentState>>(
        map: &BTreeMap<AgentKey, Row>,
        state: AgentIdentityState,
    ) -> Self {
        let mut allocator = Self {
            state,
            ordinals: BTreeMap::new(),
        };
        allocator.state.names.retain(|_, owner| {
            map.get(owner)
                .is_some_and(|state| !state.borrow().is_provider_subagent())
        });
        for (key, state) in map {
            allocator.restore_carried_row(key, state.borrow());
        }
        allocator
    }

    /// Restore a hydrated carryover row's handle and ordinal claims without
    /// evicting any active claim already seated in this allocator.
    pub(super) fn restore_carried_row(&mut self, key: &AgentKey, state: &AgentState) {
        if !state.is_provider_subagent()
            && let Some(name) = state.name.as_deref().filter(|name| valid_agent_name(name))
        {
            self.state
                .names
                .entry(name.to_owned())
                .or_insert_with(|| key.clone());
        }
        if let Some(ordinal) = state.kind_ordinal {
            self.ordinals
                .entry((key.0.clone(), ordinal))
                .or_insert_with(|| key.1.clone());
            self.state.raise_next_ordinal(&key.0, ordinal);
        }
    }

    pub(super) fn into_state(self) -> AgentIdentityState {
        self.state
    }

    pub(super) fn mark_side_session(&mut self, agent_id: AgentSessionId) {
        self.state.side_sessions.insert(agent_id);
    }

    pub(super) fn is_side_session(&self, agent_id: &AgentSessionId) -> bool {
        self.state.is_side_session(agent_id)
    }

    pub(super) fn reset_ordinals(&mut self) {
        self.ordinals.clear();
        self.state.next_ordinal.clear();
    }

    /// After a swap, two rows of one launch carry its handle, and the owner need not be
    /// the launch's holder: `Self::from_map_and_state` re-adds a handle whose owner
    /// left the map from the first row in key order that carries it.
    pub(super) fn owner_for_name(&self, name: &str) -> Option<AgentKey> {
        self.state.names.get(name).cloned()
    }

    pub(super) fn adoptable_owner_for_name(
        &self,
        map: &BTreeMap<AgentKey, Arc<AgentState>>,
        kind: &AgentKind,
        name: &str,
        new_key: &AgentKey,
    ) -> Option<AgentKey> {
        let owner = self.state.names.get(name)?;
        if owner.0 != *kind || owner == new_key {
            return None;
        }
        if owner.1.is_provisional() {
            return Some(owner.clone());
        }
        let prior = map.get(owner)?;
        (prior.kind_ordinal.is_none() || prior.pane.is_none()).then(|| owner.clone())
    }

    pub(super) fn adoptable_owner_for_pane(
        &self,
        map: &BTreeMap<AgentKey, Arc<AgentState>>,
        kind: &AgentKind,
        pane_id: &PaneId,
        new_key: &AgentKey,
        takes: impl Fn(&AgentState) -> bool,
    ) -> Option<AgentKey> {
        map.iter()
            .filter_map(|(owner, state)| {
                if owner == new_key
                    || owner.0 != *kind
                    || !owner.1.is_provisional()
                    || !takes(state)
                {
                    return None;
                }
                let pane = state.pane.as_ref()?;
                if pane.pane_id.as_str() != pane_id.as_str() {
                    return None;
                }
                Some((owner, state))
            })
            .max_by_key(|(_, state)| (state.registered_at, state.kind_ordinal))
            .map(|(owner, _)| owner.clone())
    }

    pub(super) fn release_key(&mut self, key: &AgentKey) {
        self.state.names.retain(|_, owner| owner != key);
        self.ordinals.retain(|_, owner| owner != &key.1);
    }

    pub(super) fn consume_launch_key(&mut self, key: &AgentKey) {
        if key.1.is_provisional() {
            self.state.consumed_launches.insert(key.1.clone());
        }
    }

    pub(super) fn launch_consumed(&self, agent_id: &AgentSessionId) -> bool {
        self.state.launch_consumed(agent_id)
    }

    pub(super) fn assign(
        &mut self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        observation: &AgentLifecycleObservation,
        prior: Option<&AgentState>,
        adopting_root: bool,
        map: &BTreeMap<AgentKey, Arc<AgentState>>,
    ) -> CardIdentity {
        let key = (kind.clone(), agent_id.clone());
        let child = observation.parent_agent_id.is_some()
            || prior.is_some_and(AgentState::is_provider_subagent);
        let name = if child {
            self.release_child_names(&key, map);
            let name_prior = (!adopting_root).then_some(prior).flatten();
            self.assign_child_name(observation.agent_name.as_deref(), name_prior, agent_id)
        } else {
            self.assign_name(&key, observation, prior, |owner| {
                map.get(owner).map(Arc::as_ref)
            })
        };
        let name_explicit = observation.parent_agent_id.is_some()
            && observation.agent_name.as_deref() == Some(name.as_str())
            || (!adopting_root
                && prior
                    .and_then(|state| state.name.as_deref())
                    .is_some_and(|prior_name| {
                        prior.is_some_and(|state| state.name_explicit) && name == prior_name
                    }));
        let kind_ordinal =
            self.assign_ordinal_candidate(kind, agent_id, observation.launch.kind_ordinal, prior);
        CardIdentity {
            name,
            name_explicit,
            kind_ordinal,
        }
    }

    /// Release any handle owned by a newly parented child and re-seat each
    /// released name onto the first surviving non-subagent row holding it,
    /// matching `from_map_and_state` so warm and cold folds agree.
    fn release_child_names(&mut self, key: &AgentKey, map: &BTreeMap<AgentKey, Arc<AgentState>>) {
        let released: Vec<String> = self
            .state
            .names
            .iter()
            .filter(|(_, owner)| *owner == key)
            .map(|(name, _)| name.clone())
            .collect();
        for name in released {
            self.state.names.remove(&name);
            if let Some((owner, _)) = map.iter().find(|(candidate, state)| {
                *candidate != key
                    && !state.is_provider_subagent()
                    && state.name.as_deref() == Some(name.as_str())
            }) {
                self.state.names.insert(name, owner.clone());
            }
        }
    }

    pub(super) fn assign_launch(
        &mut self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        payload: &AgentLaunchPayload,
        prior: Option<&AgentState>,
        map: &BTreeMap<AgentKey, Arc<AgentState>>,
    ) -> CardIdentity {
        let key = (kind.clone(), agent_id.clone());
        // Only a swap's reservation, the launch event at an epoch above every
        // row of its launch, claims its agent's handle through the launch; any
        // other launch row takes a name only while no other row owns it.
        let claimant = payload.launch.epoch.map(|epoch| Claimant {
            launch: payload.launch_id.as_ref().unwrap_or(agent_id),
            epoch,
        });
        let name = self.assign_name_candidate(
            &key,
            Some(payload.agent_name.as_str()),
            prior,
            agent_id,
            claimant,
            |owner| map.get(owner).map(Arc::as_ref),
        );
        let name_explicit = payload.agent_name_explicit && name == payload.agent_name;
        let kind_ordinal =
            self.assign_ordinal_candidate(kind, agent_id, payload.launch.kind_ordinal, prior);
        CardIdentity {
            name,
            name_explicit,
            kind_ordinal,
        }
    }

    fn assign_existing<'a>(
        &mut self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        prior: Option<&AgentState>,
        row_for: impl Fn(&AgentKey) -> Option<&'a AgentState>,
    ) -> CardIdentity {
        let key = (kind.clone(), agent_id.clone());
        let name = if prior.is_some_and(AgentState::is_provider_subagent) {
            self.assign_child_name(None, prior, agent_id)
        } else {
            self.assign_name_candidate(
                &key,
                None,
                prior,
                agent_id,
                prior.map(Claimant::of),
                row_for,
            )
        };
        let name_explicit =
            prior
                .and_then(|state| state.name.as_deref())
                .is_some_and(|prior_name| {
                    prior.is_some_and(|state| state.name_explicit) && name == prior_name
                });
        let kind_ordinal = self.assign_ordinal_candidate(kind, agent_id, None, prior);
        CardIdentity {
            name,
            name_explicit,
            kind_ordinal,
        }
    }

    fn assign_name<'a>(
        &mut self,
        key: &AgentKey,
        observation: &AgentLifecycleObservation,
        prior: Option<&AgentState>,
        row_for: impl Fn(&AgentKey) -> Option<&'a AgentState>,
    ) -> String {
        let prior_name = prior
            .and_then(|state| state.name.as_deref())
            .filter(|name| valid_agent_name(name));
        let stamped = observation
            .agent_name
            .as_deref()
            .filter(|name| valid_agent_name(name));
        // A revived closed row keeps its recorded handle over the picker
        // launch's stamp; a live row takes a later stamped name.
        let candidate = if prior.is_some_and(|state| state.ended_at.is_some()) {
            prior_name.or(stamped)
        } else {
            stamped.or(prior_name)
        };
        self.assign_name_candidate(
            key,
            candidate,
            prior,
            &key.1,
            prior.map(Claimant::of),
            row_for,
        )
    }

    fn assign_child_name(
        &self,
        candidate: Option<&str>,
        prior: Option<&AgentState>,
        fallback_id: &AgentSessionId,
    ) -> String {
        if let Some(name) = candidate.filter(|name| valid_agent_name(name)) {
            return name.to_owned();
        }
        if let Some(name) = prior
            .and_then(|state| state.name.as_deref())
            .filter(|name| valid_agent_name(name))
        {
            return name.to_owned();
        }
        crate::agents::petname::mint_for_session(fallback_id, |name| {
            self.state.names.contains_key(name)
        })
    }

    fn assign_name_candidate<'a>(
        &mut self,
        key: &AgentKey,
        candidate: Option<&str>,
        prior: Option<&AgentState>,
        fallback_id: &AgentSessionId,
        claimant: Option<Claimant<'_>>,
        row_for: impl Fn(&AgentKey) -> Option<&'a AgentState>,
    ) -> String {
        let prior_name = prior
            .and_then(|state| state.name.as_deref())
            .filter(|name| valid_agent_name(name));
        for name in candidate.into_iter().chain(prior_name) {
            match self.name_claim(name, key, claimant, &row_for) {
                NameClaim::Take => {
                    self.state.names.insert(name.to_owned(), key.clone());
                    return name.to_owned();
                }
                NameClaim::Share => return name.to_owned(),
                NameClaim::Taken => {}
            }
        }
        let name = crate::agents::petname::mint_for_session(fallback_id, |name| {
            self.state.names.get(name).is_some_and(|owner| owner != key)
        });
        self.state.names.insert(name.clone(), key.clone());
        name
    }

    fn name_claim<'a>(
        &self,
        name: &str,
        key: &AgentKey,
        claimant: Option<Claimant<'_>>,
        row_for: impl Fn(&AgentKey) -> Option<&'a AgentState>,
    ) -> NameClaim {
        let Some(owner) = self.state.names.get(name).filter(|owner| *owner != key) else {
            return NameClaim::Take;
        };
        let Some(claimant) = claimant else {
            return NameClaim::Taken;
        };
        match row_for(owner) {
            Some(row) if row.launch_key() == claimant.launch => {
                if claimant.epoch >= row.epoch {
                    NameClaim::Take
                } else {
                    NameClaim::Share
                }
            }
            _ => NameClaim::Taken,
        }
    }

    fn assign_ordinal_candidate(
        &mut self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        candidate: Option<u32>,
        prior: Option<&AgentState>,
    ) -> u32 {
        let candidate = candidate.or_else(|| prior.and_then(|state| state.kind_ordinal));
        if let Some(ordinal) = candidate
            && self.ordinal_candidate_allowed(kind, agent_id, ordinal, prior)
        {
            self.ordinals
                .insert((kind.clone(), ordinal), agent_id.clone());
            self.state.raise_next_ordinal(kind, ordinal);
            return ordinal;
        }
        let mut next = self
            .state
            .next_ordinal
            .get(kind)
            .copied()
            .unwrap_or(1)
            .max(1);
        while !self.ordinal_available_for(kind, agent_id, next) {
            next = next.saturating_add(1);
        }
        self.ordinals.insert((kind.clone(), next), agent_id.clone());
        self.state.raise_next_ordinal(kind, next);
        next
    }

    fn ordinal_available_for(
        &self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        ordinal: u32,
    ) -> bool {
        self.ordinals
            .get(&(kind.clone(), ordinal))
            .is_none_or(|owner| owner == agent_id)
    }

    fn ordinal_candidate_allowed(
        &self,
        kind: &AgentKind,
        agent_id: &AgentSessionId,
        ordinal: u32,
        prior: Option<&AgentState>,
    ) -> bool {
        if !self.ordinal_available_for(kind, agent_id, ordinal) {
            return false;
        }
        if prior.and_then(|state| state.kind_ordinal) == Some(ordinal) {
            return true;
        }
        ordinal >= self.state.next_ordinal.get(kind).copied().unwrap_or(1)
    }
}
