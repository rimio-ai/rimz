use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::project::{
    AgentIdentityState, FoldEvent, LaunchInstanceKey, agent_event_key, agent_mut,
    backfill_agent_identities, decode_events, ended_pane_key, launch_instance_key,
    message_agent_key, reduce_agent_states_seeded_with_identity, row_key, unstamp_for_rebirth,
};
use super::{Result, SnapshotErr};
use crate::agents::AgentState;
use crate::disk::atomic::{self, write_temp_then_rename};
use crate::disk::parse_cache::{FileStamp, ParseCache, StampedPath};
use crate::disk::paths::StatePaths;
use crate::disk::retention::RESUME_OUTCOME_RETENTION_SECS;
use crate::ids::{AgentKind, AgentSessionId, MessageId, PaneId};
use crate::store::event::EventEnvelope;
use crate::store::event::EventKind;
use crate::store::event_log::{self};
use crate::store::message::{DeliveryGate, MessageBody, MessageStatus};
use crate::store::runtime;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct EventCarryover {
    #[serde(default)]
    agents: Vec<AgentState>,
    #[serde(default)]
    agent_identity: AgentIdentityState,
    #[serde(default)]
    resume_outcomes: Vec<ResumeOutcome>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeOutcome {
    pub message_id: MessageId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub agent_name: Option<String>,
    pub status: MessageStatus,
    pub enqueued_at: Timestamp,
    pub updated_at: Timestamp,
}

#[doc(hidden)]
pub mod testkit {
    use std::sync::atomic::{AtomicU64, Ordering};

    static CARRYOVER_BYTES_PARSED: AtomicU64 = AtomicU64::new(0);
    static ROLLUP_ROWS_MATERIALIZED: AtomicU64 = AtomicU64::new(0);
    static FOLD_ROW_COPIES: AtomicU64 = AtomicU64::new(0);

    #[cfg(any(test, feature = "testkit"))]
    pub fn rollup_rows_materialized() -> u64 {
        ROLLUP_ROWS_MATERIALIZED.load(Ordering::Relaxed)
    }

    pub(crate) fn count_rows_materialized(n: u64) {
        ROLLUP_ROWS_MATERIALIZED.fetch_add(n, Ordering::Relaxed);
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn fold_row_copies() -> u64 {
        FOLD_ROW_COPIES.load(Ordering::Relaxed)
    }

    pub(in crate::store::snapshot) fn count_row_copies(n: u64) {
        FOLD_ROW_COPIES.fetch_add(n, Ordering::Relaxed);
    }

    #[cfg(feature = "testkit")]
    pub fn carryover_bytes_parsed() -> u64 {
        CARRYOVER_BYTES_PARSED.load(Ordering::Relaxed)
    }

    pub(super) fn count_bytes_parsed(n: u64) {
        CARRYOVER_BYTES_PARSED.fetch_add(n, Ordering::Relaxed);
        crate::lane::count_event_log_bytes_read(n);
    }
}

fn read_carryover(path: &Path) -> Result<EventCarryover> {
    match fs::read(path) {
        Ok(bytes) => {
            testkit::count_bytes_parsed(bytes.len() as u64);
            serde_json::from_slice(&bytes).map_err(|source| SnapshotErr::Json {
                path: path.to_path_buf(),
                source,
            })
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(EventCarryover::default()),
        Err(source) => Err(SnapshotErr::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[must_use = "durability barrier; check the result"]
fn write_carryover(path: &Path, carryover: &EventCarryover) -> Result<()> {
    write_temp_then_rename(path, carryover)?;
    Ok(())
}

type CarryoverIndex<K> = OnceLock<HashMap<K, Vec<Arc<AgentState>>>>;

#[derive(Clone, Debug, Default)]
pub(super) struct FoldCarryover {
    agents: Vec<Arc<AgentState>>,
    agent_identity: AgentIdentityState,
    resume_outcomes: Vec<ResumeOutcome>,
    reborn: OnceLock<Arc<Self>>,
    provisionals: OnceLock<Vec<Arc<AgentState>>>,
    by_instance: CarryoverIndex<LaunchInstanceKey>,
    ended_by_pane: CarryoverIndex<(AgentKind, PaneId)>,
}

impl FoldCarryover {
    fn from_raw(mut raw: EventCarryover) -> Self {
        for agent in &mut raw.agents {
            let prompt = agent.prompt.clone();
            agent.normalize_prompt_labels();
            if agent.prompt != prompt {
                agent.prompt_wake_only |= prompt
                    .as_deref()
                    .is_some_and(crate::store::message::prompt_is_wake_only);
            }
            agent.trim_ended_text();
            agent.root_lane = agent.in_trunk();
        }
        let mut agents: Vec<_> = raw.agents.into_iter().map(Arc::new).collect();
        backfill_agent_identities(&mut agents, raw.agent_identity.clone());
        let agents = agents
            .into_iter()
            .map(|agent| (row_key(&agent), agent))
            .collect::<BTreeMap<_, _>>()
            .into_values()
            .collect();
        Self {
            agents,
            agent_identity: raw.agent_identity,
            resume_outcomes: raw.resume_outcomes,
            ..Self::default()
        }
    }

    fn provisionals(&self) -> &[Arc<AgentState>] {
        self.provisionals.get_or_init(|| {
            self.agents
                .iter()
                .filter(|agent| agent.agent_id.is_provisional())
                .cloned()
                .collect()
        })
    }

    pub(super) fn same_instance(&self, instance: &LaunchInstanceKey) -> &[Arc<AgentState>] {
        if self.agents.is_empty() {
            return &[];
        }
        self.by_instance
            .get_or_init(|| {
                group_carryover(&self.agents, |agent| {
                    (!agent.agent_id.is_provisional())
                        .then(|| launch_instance_key(agent))
                        .flatten()
                })
            })
            .get(instance)
            .map_or(&[], Vec::as_slice)
    }

    pub(super) fn ended_on_pane(&self, kind: &AgentKind, pane_id: &PaneId) -> &[Arc<AgentState>] {
        if self.agents.is_empty() {
            return &[];
        }
        let index = self
            .ended_by_pane
            .get_or_init(|| group_carryover(&self.agents, ended_pane_key));
        if index.is_empty() {
            return &[];
        }
        index
            .get(&(kind.clone(), pane_id.clone()))
            .map_or(&[], Vec::as_slice)
    }

    fn get(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> Option<&Arc<AgentState>> {
        self.agents
            .binary_search_by(|agent| (&agent.kind, &agent.agent_id).cmp(&(kind, agent_id)))
            .ok()
            .map(|index| &self.agents[index])
    }

    fn unstamped_for_rebirth(&self) -> Arc<Self> {
        Arc::clone(self.reborn.get_or_init(|| {
            let mut agents = self.agents.clone();
            unstamp_for_rebirth(&mut agents);
            Arc::new(Self {
                agents,
                agent_identity: self.agent_identity.clone(),
                resume_outcomes: self.resume_outcomes.clone(),
                ..Self::default()
            })
        }))
    }
}

fn group_carryover<K: Eq + std::hash::Hash>(
    agents: &[Arc<AgentState>],
    mut key: impl FnMut(&AgentState) -> Option<K>,
) -> HashMap<K, Vec<Arc<AgentState>>> {
    let mut index: HashMap<K, Vec<Arc<AgentState>>> = HashMap::new();
    for agent in agents {
        if let Some(key) = key(agent) {
            index.entry(key).or_default().push(Arc::clone(agent));
        }
    }
    index
}

fn stamp_root_lane(agent: &mut Arc<AgentState>) {
    let root_lane = agent.in_trunk();
    if agent.root_lane != root_lane {
        agent_mut(agent).root_lane = root_lane;
    }
}

thread_local! {
    static CARRYOVER_PARSE_CACHE: ParseCache<FoldCarryover> = const { ParseCache::new() };
}

fn fold_carryover(path: &Path) -> Result<Arc<FoldCarryover>> {
    let stamped = StampedPath::of(path);
    if let Some(carryover) = CARRYOVER_PARSE_CACHE.with(|cache| cache.get_stamped(&stamped)) {
        return Ok(carryover);
    }
    let carryover = Arc::new(FoldCarryover::from_raw(read_carryover(path)?));
    CARRYOVER_PARSE_CACHE.with(|cache| cache.store_stamped(&stamped, Arc::clone(&carryover)));
    Ok(carryover)
}

fn workspace_carryover(paths: &StatePaths) -> Result<Arc<FoldCarryover>> {
    crate::workspace::record::sync_host_pid_ns_authority(&paths.workspace_record);
    fold_carryover(&paths.agents_carryover)
}

#[derive(Clone, Debug, Default)]
pub struct AgentRollup {
    base: Arc<FoldCarryover>,
    live: Arc<[Arc<AgentState>]>,
    retired: Arc<[Arc<AgentState>]>,
}

impl AgentRollup {
    fn layered(
        base: Arc<FoldCarryover>,
        raw_agents: &[Arc<AgentState>],
        identity: &AgentIdentityState,
    ) -> Self {
        let live = raw_agents
            .iter()
            .filter(|live| {
                base.get(&live.kind, &live.agent_id)
                    .is_none_or(|carried| carried.last_seen <= live.last_seen)
            })
            .cloned()
            .collect();
        let retired = base
            .provisionals()
            .iter()
            .filter(|carried| identity.launch_consumed(&carried.agent_id))
            .cloned()
            .collect();
        Self {
            base,
            live,
            retired,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &AgentState> + Clone {
        self.iter_shared().map(Arc::as_ref)
    }

    fn iter_shared(&self) -> impl Iterator<Item = &Arc<AgentState>> + Clone {
        let retired = &self.retired;
        let mut base = self
            .base
            .agents
            .iter()
            .filter(move |carried| !retired.iter().any(|row| Arc::ptr_eq(row, carried)))
            .peekable();
        let mut live = self.live.iter().peekable();
        std::iter::from_fn(move || match (base.peek(), live.peek()) {
            (Some(carried), Some(fresh)) => {
                match (&carried.kind, &carried.agent_id).cmp(&(&fresh.kind, &fresh.agent_id)) {
                    Ordering::Less => base.next(),
                    Ordering::Greater => live.next(),
                    Ordering::Equal => {
                        base.next();
                        live.next()
                    }
                }
            }
            (Some(_), None) => base.next(),
            (None, _) => live.next(),
        })
    }

    pub fn len(&self) -> usize {
        self.iter().count()
    }

    pub fn find(&self, kind: &str, agent_id: &AgentSessionId) -> Option<&AgentState> {
        if self.base.agents.is_empty() {
            return self
                .live
                .iter()
                .find(|agent| agent.kind == kind && agent.agent_id == *agent_id)
                .map(Arc::as_ref);
        }
        let by_key =
            |agent: &Arc<AgentState>| (agent.kind.as_str(), &agent.agent_id).cmp(&(kind, agent_id));
        if let Ok(index) = self.live.binary_search_by(by_key) {
            return Some(&self.live[index]);
        }
        let carried = &self.base.agents[self.base.agents.binary_search_by(by_key).ok()?];
        (!self.retired.iter().any(|row| Arc::ptr_eq(row, carried))).then_some(carried.as_ref())
    }

    pub fn is_empty(&self) -> bool {
        self.base.agents.is_empty() && self.live.is_empty()
    }

    pub fn to_vec(&self) -> Vec<AgentState> {
        let agents: Vec<_> = self.iter().cloned().collect();
        testkit::count_rows_materialized(agents.len() as u64);
        agents
    }
}

impl From<Vec<AgentState>> for AgentRollup {
    fn from(rows: Vec<AgentState>) -> Self {
        Self {
            base: Arc::default(),
            live: rows.into_iter().map(Arc::new).collect(),
            retired: Arc::default(),
        }
    }
}

#[cfg(test)]
pub(crate) fn agent_rollup_with_carryover(
    events: &[EventEnvelope],
    carryover_agents: Vec<AgentState>,
) -> Vec<AgentState> {
    let events = decode_events(events);
    fold_delta(
        FoldDeltaSeed::default(),
        Arc::new(FoldCarryover::from_raw(EventCarryover {
            agents: carryover_agents,
            ..EventCarryover::default()
        })),
        &events,
        Timestamp::now(),
    )
    .expect("fold fixture")
    .merged
    .to_vec()
}

const ROLLUP_CACHE_VERSION: u32 = 110;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RollupCache {
    version: u32,
    extent: event_log::LogExtent,
    #[serde(default)]
    file_id: Option<LogFileId>,
    raw_agents: Vec<Arc<AgentState>>,
    #[serde(default)]
    resume_outcomes: Vec<ResumeOutcome>,
    #[serde(default)]
    agent_identity: AgentIdentityState,
    #[serde(default)]
    saw_session_rebirth: bool,
}

#[derive(Clone, Debug)]
pub struct Rollup {
    base: Arc<RollupCache>,
    identity: Option<AgentIdentityState>,
    pub agents: AgentRollup,
    pub resume_outcomes: Vec<ResumeOutcome>,
}

impl Rollup {
    pub fn extent(&self) -> event_log::LogExtent {
        self.base.extent
    }

    pub fn is_side_session(&self, agent_id: &AgentSessionId) -> bool {
        self.identity
            .as_ref()
            .unwrap_or(&self.base.agent_identity)
            .is_side_session(agent_id)
    }

    #[cfg(test)]
    pub(super) fn from_agents(agents: Vec<AgentState>) -> Self {
        Self {
            base: Arc::new(RollupCache {
                version: ROLLUP_CACHE_VERSION,
                extent: event_log::LogExtent {
                    generation: 0,
                    offset: 0,
                },
                file_id: None,
                raw_agents: Vec::new(),
                resume_outcomes: Vec::new(),
                agent_identity: AgentIdentityState::default(),
                saw_session_rebirth: false,
            }),
            identity: None,
            agents: AgentRollup::from(agents),
            resume_outcomes: Vec::new(),
        }
    }
}

fn read_rollup_cache(path: &Path) -> Option<Arc<RollupCache>> {
    let meta = fs::metadata(path).ok()?;
    let stamped = StampedPath {
        path: path.to_path_buf(),
        stamp: FileStamp::from_metadata(&meta),
    };
    if let Some(cache) = ROLLUP_PARSE_CACHE.with(|cache| cache.get_stamped(&stamped)) {
        return Some(cache);
    }
    let bytes = fs::read(path).ok()?;
    #[cfg(feature = "testkit")]
    crate::testkit::WORK_COUNTERS
        .rollup_bytes_parsed
        .fetch_add(bytes.len() as u64, std::sync::atomic::Ordering::Relaxed);
    let cache: RollupCache = serde_json::from_slice(&bytes).ok()?;
    let cache = (cache.version == ROLLUP_CACHE_VERSION).then_some(cache)?;
    let cache = Arc::new(cache);
    ROLLUP_PARSE_CACHE.with(|slot| slot.store_stamped(&stamped, Arc::clone(&cache)));
    Some(cache)
}

fn owned_base(base: Arc<RollupCache>) -> RollupCache {
    Arc::unwrap_or_clone(base)
}

#[derive(Serialize, Deserialize)]
struct LogGeneration {
    generation: u64,
}

pub fn lifecycle_log_generation(paths: &StatePaths) -> u64 {
    read_log_generation(paths).unwrap_or(0)
}

fn read_log_generation(paths: &StatePaths) -> Option<u64> {
    use std::io::Read;

    const MAX_RECORD_BYTES: u64 = 1_024;
    let mut bytes = Vec::new();
    fs::File::open(&paths.log_generation)
        .ok()?
        .take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let record: LogGeneration = serde_json::from_slice(&bytes).ok()?;
    Some(record.generation)
}

pub(crate) fn advance_log_generation(paths: &StatePaths) -> Result<()> {
    let generation = lifecycle_log_generation(paths).saturating_add(1);
    write_temp_then_rename(&paths.log_generation, &LogGeneration { generation })?;
    Ok(())
}

thread_local! {
    static ROLLUP_PARSE_CACHE: ParseCache<RollupCache> = const { ParseCache::new() };
}

#[must_use = "atomicity barrier; check the result"]
pub(super) fn write_rollup_cache(paths: &StatePaths, rollup: &Rollup) -> Result<()> {
    let Some(path) = paths.rollup_cache() else {
        return Ok(());
    };
    let _ = atomic::sweep_stale_temp_siblings(&path, Duration::from_secs(3_600));
    atomic::write_checkpoint(&path, &*rollup.base)?;
    Ok(())
}

struct FoldedDelta {
    raw_agents: Vec<Arc<AgentState>>,
    agent_identity: AgentIdentityState,
    saw_session_rebirth: bool,
    merged: AgentRollup,
    resume_outcomes: Vec<ResumeOutcome>,
    merged_resume_outcomes: Vec<ResumeOutcome>,
}

#[derive(Default)]
struct FoldDeltaSeed {
    agents: BTreeMap<(AgentKind, AgentSessionId), Arc<AgentState>>,
    identity: AgentIdentityState,
    resume_outcomes: Vec<ResumeOutcome>,
    saw_session_rebirth: bool,
}

impl FoldDeltaSeed {
    fn hydrate(&mut self, carried: &Arc<AgentState>) {
        if !self.identity.launch_consumed(&carried.agent_id) {
            self.agents
                .entry(row_key(carried))
                .or_insert_with(|| Arc::clone(carried));
        }
    }
}

fn fold_delta(
    mut seed: FoldDeltaSeed,
    carryover: Arc<FoldCarryover>,
    events: &[FoldEvent<'_>],
    now: Timestamp,
) -> Result<FoldedDelta> {
    let rebirth_precedes_delta = seed.saw_session_rebirth;
    let rebirth = events
        .iter()
        .position(|event| matches!(event.kind, EventKind::SessionRebirth));
    seed.saw_session_rebirth |= rebirth.is_some();
    let carryover = if rebirth_precedes_delta {
        carryover.unstamped_for_rebirth()
    } else {
        carryover
    };

    let (before_rebirth, after_rebirth) = events.split_at(rebirth.unwrap_or(0));
    for delta in std::iter::once(before_rebirth)
        .filter(|delta| !delta.is_empty())
        .chain(std::iter::once(after_rebirth))
    {
        let starts_with_rebirth = delta
            .first()
            .is_some_and(|event| matches!(event.kind, EventKind::SessionRebirth));
        if starts_with_rebirth {
            for carried in &carryover.agents {
                if carried.ended_at.is_none() {
                    seed.hydrate(carried);
                }
            }
        }
        for event in delta {
            let key = match &event.kind {
                EventKind::Message { payload, .. } => message_agent_key(
                    seed.agents
                        .values()
                        .chain(carryover.agents.iter())
                        .map(Arc::as_ref),
                    payload,
                ),
                _ => agent_event_key(event),
            };
            let Some(key) = key else {
                continue;
            };
            let predecessor = match &event.kind {
                EventKind::AgentLifecycle(payload) => payload
                    .observation
                    .compacted_from
                    .as_ref()
                    .map(|id| (key.0.clone(), id.clone())),
                _ => None,
            };
            let launch = match &event.kind {
                EventKind::AgentLifecycle(payload) => payload.observation.launch_id.as_ref(),
                EventKind::AgentAttach(payload) => payload.launch_id.as_ref(),
                _ => None,
            };
            if let EventKind::AgentLaunch(payload) = &event.kind {
                let launch = payload.launch_id.as_ref().unwrap_or(&payload.agent_id);
                let epoch = payload.launch.epoch.unwrap_or(0);
                for carried in carryover.agents.iter().filter(|carried| {
                    carried.kind == key.0
                        && carried.launch_key() == launch
                        && carried.epoch >= epoch
                }) {
                    seed.hydrate(carried);
                }
            }
            if let Some(launch) = launch {
                for carried in carryover.provisionals().iter().filter(|carried| {
                    carried.kind == key.0 && carried.launch_id.as_ref() == Some(launch)
                }) {
                    seed.hydrate(carried);
                }
            }
            for key in std::iter::once(key).chain(predecessor) {
                if !seed.agents.contains_key(&key)
                    && let Some(carried) = carryover.get(&key.0, &key.1)
                {
                    seed.hydrate(carried);
                }
            }
        }
        let saw_session_rebirth = rebirth_precedes_delta || starts_with_rebirth;
        (seed.agents, seed.identity) = reduce_agent_states_seeded_with_identity(
            seed.agents,
            seed.identity,
            delta,
            saw_session_rebirth,
            &carryover,
        );
    }

    let (map, mut agent_identity) = (seed.agents, seed.identity);
    let resume_outcomes = fold_resume_outcomes(
        seed.resume_outcomes
            .into_iter()
            .chain(events.iter().filter_map(resume_outcome_for_event)),
        now,
    );
    let mut raw_agents: Vec<_> = map.into_values().collect();
    let provisional: Vec<_> = raw_agents
        .iter()
        .enumerate()
        .filter(|(_, agent)| seed.saw_session_rebirth && agent.kind_ordinal.is_none())
        .map(|(index, agent)| (index, agent.name.clone(), agent.name_explicit))
        .collect();
    let reducer_identity = (!provisional.is_empty()).then(|| agent_identity.clone());
    let merged_resume_outcomes = fold_resume_outcomes(
        carryover
            .resume_outcomes
            .iter()
            .chain(&resume_outcomes)
            .cloned(),
        now,
    );
    let carryover = if seed.saw_session_rebirth && !rebirth_precedes_delta {
        carryover.unstamped_for_rebirth()
    } else {
        carryover
    };
    if seed.saw_session_rebirth {
        agent_identity = backfill_agent_identities(&mut raw_agents, agent_identity);
    }
    for agent in &mut raw_agents {
        stamp_root_lane(agent);
    }
    let merged = AgentRollup::layered(carryover, &raw_agents, &agent_identity);

    for (index, name, name_explicit) in provisional {
        let agent = agent_mut(&mut raw_agents[index]);
        agent.name = name;
        agent.name_explicit = name_explicit;
        agent.kind_ordinal = None;
    }
    if let Some(identity) = reducer_identity {
        agent_identity = identity;
    }

    Ok(FoldedDelta {
        raw_agents,
        agent_identity,
        saw_session_rebirth: seed.saw_session_rebirth,
        merged,
        resume_outcomes,
        merged_resume_outcomes,
    })
}

pub(crate) fn catch_up_rollup(paths: &StatePaths) -> Result<Rollup> {
    crate::workspace::record::sync_host_pid_ns_authority(&paths.workspace_record);
    thread_local! {
        static THREAD_ROLLUP: Cell<Option<ThreadRollup>> = const { Cell::new(None) };
    }
    THREAD_ROLLUP.with(|slot| {
        let mut held = slot
            .take()
            .filter(|held| held.inputs == FoldInputs::of(paths))
            .unwrap_or_else(|| ThreadRollup {
                inputs: FoldInputs::of(paths),
                cursor: RollupCursor::new(),
            });
        let read = held.cursor.fold(paths);
        slot.set(Some(held));
        read
    })
}

struct ThreadRollup {
    inputs: FoldInputs,
    cursor: RollupCursor,
}

#[derive(PartialEq, Eq)]
struct FoldInputs {
    events_log: PathBuf,
    rollup_cache: Option<PathBuf>,
    agents_carryover: PathBuf,
}

impl FoldInputs {
    fn of(paths: &StatePaths) -> Self {
        Self {
            events_log: paths.events_log.clone(),
            rollup_cache: paths.rollup_cache(),
            agents_carryover: paths.agents_carryover.clone(),
        }
    }
}

pub(in crate::store) fn catch_up_with_pending(
    paths: &StatePaths,
    pending: &[EventEnvelope],
) -> Result<Rollup> {
    let rollup = catch_up_rollup(paths)?;
    if pending.is_empty() {
        return Ok(rollup);
    }
    let seed: BTreeMap<_, _> = rollup
        .agents
        .iter_shared()
        .map(|agent| (row_key(agent), agent.clone()))
        .collect();
    let (agents, identity) = reduce_agent_states_seeded_with_identity(
        seed,
        rollup.base.agent_identity.clone(),
        &decode_events(pending),
        false,
        &FoldCarryover::default(),
    );
    Ok(Rollup {
        base: rollup.base,
        identity: Some(identity),
        agents: AgentRollup {
            base: Arc::default(),
            live: agents.into_values().collect(),
            retired: Arc::default(),
        },
        resume_outcomes: rollup.resume_outcomes,
    })
}

fn persisted_base(paths: &StatePaths, log: LogHead) -> Option<RollupCache> {
    paths
        .rollup_cache()
        .as_deref()
        .and_then(read_rollup_cache)
        .filter(|cache| log.accepts(cache))
        .map(owned_base)
}

fn catch_up_rollup_layered(paths: &StatePaths) -> Result<Rollup> {
    let generation = lifecycle_log_generation(paths);
    let log = LogHead::new(generation, fs::metadata(&paths.events_log).ok());
    catch_up_from(
        persisted_base(paths, log),
        paths,
        workspace_carryover(paths)?,
        log,
    )
}

fn catch_up_from(
    base: Option<RollupCache>,
    paths: &StatePaths,
    carryover: Arc<FoldCarryover>,
    log: LogHead,
) -> Result<Rollup> {
    let now = Timestamp::now();
    let (seed, start) = match base {
        Some(RollupCache {
            extent,
            raw_agents,
            resume_outcomes,
            agent_identity,
            saw_session_rebirth,
            ..
        }) => {
            let seed: BTreeMap<_, _> = raw_agents
                .into_iter()
                .map(|agent| (row_key(&agent), agent))
                .collect();
            (
                FoldDeltaSeed {
                    agents: seed,
                    identity: agent_identity,
                    resume_outcomes,
                    saw_session_rebirth,
                },
                extent.offset,
            )
        }
        None => (
            FoldDeltaSeed {
                identity: carryover.agent_identity.clone(),
                ..FoldDeltaSeed::default()
            },
            0,
        ),
    };
    let (delta, end) = event_log::read_from_offset(&paths.events_log, start)?;
    let decoded_delta = decode_events(&delta);
    let folded = fold_delta(seed, carryover, &decoded_delta, now)?;
    let refreshed = RollupCache {
        version: ROLLUP_CACHE_VERSION,
        extent: event_log::LogExtent {
            generation: log.generation,
            offset: end,
        },
        file_id: log.file_id,
        raw_agents: folded.raw_agents,
        resume_outcomes: folded.resume_outcomes,
        agent_identity: folded.agent_identity,
        saw_session_rebirth: folded.saw_session_rebirth,
    };
    Ok(Rollup {
        base: Arc::new(refreshed),
        identity: None,
        agents: folded.merged,
        resume_outcomes: folded.merged_resume_outcomes,
    })
}

fn fold_resume_outcomes(
    outcomes: impl IntoIterator<Item = ResumeOutcome>,
    now: Timestamp,
) -> Vec<ResumeOutcome> {
    let mut map: BTreeMap<(AgentKind, AgentSessionId, MessageId), ResumeOutcome> = BTreeMap::new();
    for outcome in outcomes {
        let key = (
            outcome.kind.clone(),
            outcome.agent_id.clone(),
            outcome.message_id.clone(),
        );
        match map.get(&key) {
            Some(existing) if resume_outcome_cmp(existing, &outcome).is_ge() => {}
            _ => {
                map.insert(key, outcome);
            }
        }
    }
    map.retain(|_, outcome| {
        now.duration_since(outcome.updated_at).as_secs() <= RESUME_OUTCOME_RETENTION_SECS
    });
    map.into_values().collect()
}

fn resume_outcome_for_event(event: &FoldEvent<'_>) -> Option<ResumeOutcome> {
    let EventKind::Message { payload, .. } = &event.kind else {
        return None;
    };
    if payload.gate != DeliveryGate::Resume
        || payload.body != MessageBody::Prompt
        || !payload.status.is_terminal()
    {
        return None;
    }
    Some(ResumeOutcome {
        message_id: payload.message_id.clone(),
        kind: payload.kind.clone(),
        agent_id: payload.agent_id.clone(),
        agent_name: payload.agent_name.clone(),
        status: payload.status,
        enqueued_at: payload.enqueued_at.unwrap_or(event.envelope.timestamp),
        updated_at: event.envelope.timestamp,
    })
}

fn resume_outcome_cmp(left: &ResumeOutcome, right: &ResumeOutcome) -> Ordering {
    left.enqueued_at
        .cmp(&right.enqueued_at)
        .then_with(|| left.updated_at.cmp(&right.updated_at))
}

pub(crate) fn stage_carryover_for_rotation(paths: &StatePaths, min_bytes: u64) -> Result<usize> {
    let generation = lifecycle_log_generation(paths);
    let meta = match fs::metadata(&paths.events_log) {
        Ok(meta) => Some(meta),
        Err(source) if source.kind() == io::ErrorKind::NotFound => None,
        Err(source) => {
            return Err(event_log::EventLogErr::Io {
                path: paths.events_log.clone(),
                source,
            }
            .into());
        }
    };
    let log = LogHead::new(generation, meta);
    let current_bytes = log.len;
    if current_bytes == 0 || current_bytes < min_bytes {
        return Ok(read_carryover(&paths.agents_carryover)?.agents.len());
    }

    crate::workspace::record::sync_host_pid_ns_authority(&paths.workspace_record);
    let base = persisted_base(paths, log);
    let carryover = Arc::new(FoldCarryover::from_raw(read_carryover(
        &paths.agents_carryover,
    )?));
    let rollup = catch_up_from(base, paths, carryover, log)?;
    let agents = retain_carryover_agents(rollup.agents.to_vec(), event_log::DEFAULT_RETENTION);
    let carryover_agents = agents.len();
    let agent_identity = rollup
        .base
        .agent_identity
        .clone()
        .with_agent_ordinals(&agents)
        .without_consumed_launches();
    write_carryover(
        &paths.agents_carryover,
        &EventCarryover {
            agents,
            agent_identity,
            resume_outcomes: rollup.resume_outcomes,
        },
    )?;
    Ok(carryover_agents)
}

pub(crate) fn prune_carryover(paths: &StatePaths, older_than: Duration) -> Result<usize> {
    let mut carryover = read_carryover(&paths.agents_carryover)?;
    let before = carryover.agents.len();
    carryover.agents = retain_carryover_agents(carryover.agents, older_than);
    let removed = before.saturating_sub(carryover.agents.len());
    if removed > 0 {
        write_carryover(&paths.agents_carryover, &carryover)?;
    }
    Ok(removed)
}

fn retain_carryover_agents(agents: Vec<AgentState>, older_than: Duration) -> Vec<AgentState> {
    let cutoff = Timestamp::now() - older_than;
    agents
        .into_iter()
        .filter(|agent| {
            agent.last_seen >= cutoff
                || agent.runtime_owner.as_ref().is_some_and(|owner| {
                    runtime::owner_liveness(owner) != crate::proc::ProcessLiveness::Dead
                })
        })
        .collect()
}

#[derive(Debug, Default)]
pub struct RollupCursor {
    held: Option<CursorState>,
}

#[derive(Debug)]
struct CursorState {
    rollup: Rollup,
    carryover: FileStamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LogFileId {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl LogFileId {
    #[cfg(unix)]
    fn of(meta: &fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    #[cfg(not(unix))]
    fn of(_meta: &fs::Metadata) -> Option<Self> {
        None
    }
}

#[derive(Clone, Copy)]
struct LogHead {
    generation: u64,
    len: u64,
    file_id: Option<LogFileId>,
}

impl LogHead {
    fn new(generation: u64, meta: Option<fs::Metadata>) -> Self {
        Self {
            generation,
            len: meta.as_ref().map_or(0, fs::Metadata::len),
            file_id: meta.as_ref().and_then(LogFileId::of),
        }
    }

    fn accepts(self, cache: &RollupCache) -> bool {
        cache.extent.generation == self.generation
            && cache.file_id == self.file_id
            && cache.extent.offset <= self.len
    }
}

impl RollupCursor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fold(&mut self, paths: &StatePaths) -> Result<Rollup> {
        let generation = lifecycle_log_generation(paths);
        let log = LogHead::new(generation, fs::metadata(&paths.events_log).ok());
        let carryover_stamp = StampedPath::of(&paths.agents_carryover).stamp;
        let mut warm = None;
        if let Some(held) = self.held.take() {
            let current = log.accepts(&held.rollup.base);
            if current
                && held.rollup.extent().offset == log.len
                && held.carryover == carryover_stamp
            {
                let out = held.rollup.clone();
                self.held = Some(held);
                return Ok(out);
            }
            if current
                && held.rollup.extent().offset < log.len
                && let Ok(carryover) = workspace_carryover(paths)
            {
                warm =
                    catch_up_from(Some(owned_base(held.rollup.base)), paths, carryover, log).ok();
            }
        }
        let rollup = match warm {
            Some(rollup) => rollup,
            None => catch_up_rollup_layered(paths)?,
        };
        self.held = Some(CursorState {
            rollup: rollup.clone(),
            carryover: carryover_stamp,
        });
        Ok(rollup)
    }
}

#[cfg(test)]
mod tests;
