use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::RuntimePaths;
use crate::agents::{AgentCardRef, AgentState, AgentStatus, ProviderCapacity, TurnErrorClass};
use crate::config::ResumeConfig;
use crate::disk::atomic::write_temp_then_rename_cache;
use crate::disk::parse_cache::KeyedParseCache;
use crate::ids::{AgentKind, AgentSessionId, MessageId, PaneId, WorkspaceId};
use crate::store::message::{DeliveryGate, MessageBody, MessageStatus};
#[cfg(test)]
use crate::store::snapshot::PaneAgent;
use crate::store::snapshot::ResumeOutcome;
use crate::store::snapshot::SidebarSnapshot;

const AUTO_CONTINUE_RETRY_INTERVAL: Duration = Duration::from_secs(120);

pub struct CardStatus {
    store: Option<crate::Store>,
    demotion: OnceCell<crate::agents::ParkDemotion>,
    refusals: OnceCell<crate::agents::ParkDemotion>,
}

impl CardStatus {
    pub fn new(store: &crate::Store) -> Self {
        Self {
            store: Some(store.clone()),
            demotion: OnceCell::new(),
            refusals: OnceCell::new(),
        }
    }

    pub fn from_demotion(demotion: crate::agents::ParkDemotion) -> Self {
        Self {
            store: None,
            demotion: demotion.into(),
            refusals: OnceCell::new(),
        }
    }

    pub fn status(
        &self,
        snapshot: &SidebarSnapshot,
        agent: &AgentState,
        now: Timestamp,
    ) -> AgentStatus {
        let status =
            if agent.budget_park.is_none() && self.refusals(snapshot, now).left_model(agent, now) {
                match agent.status {
                    AgentStatus::Running | AgentStatus::Failed => AgentStatus::Idle,
                    status => status,
                }
            } else {
                self.pause_status(snapshot, agent, agent.effective_status(now), now)
            };
        if self
            .refusals(snapshot, now)
            .refused(agent, status, now)
            .is_some()
        {
            return AgentStatus::Failed;
        }
        status
    }

    pub fn held(
        &self,
        snapshot: &SidebarSnapshot,
        agent: &AgentState,
        now: Timestamp,
    ) -> Option<crate::agents::ModelHold> {
        let status = agent.effective_status(now);
        self.refusals(snapshot, now).held(agent, status, now)
    }

    pub fn held_now(
        &self,
        snapshot: &SidebarSnapshot,
        agent: &AgentState,
        now: Timestamp,
    ) -> Option<crate::agents::ModelHold> {
        let Some(store) = self.store.as_ref() else {
            return self.held(snapshot, agent, now);
        };
        read_refusals(store, snapshot, now).held(agent, agent.effective_status(now), now)
    }

    fn pause_status(
        &self,
        snapshot: &SidebarSnapshot,
        agent: &AgentState,
        status: AgentStatus,
        now: Timestamp,
    ) -> AgentStatus {
        if status != AgentStatus::Paused || agent.budget_park.is_some() {
            return status;
        }
        let Some((class, _)) = agent
            .displayed_turn_error(now)
            .filter(|(class, _)| class.pauses_turn())
        else {
            return status;
        };
        let demotion = self.demotion.get_or_init(|| {
            // A reader without a store already has fixed evidence in the cell.
            let store = self.store.as_ref().expect("fixed evidence is initialized");
            park_demotion(
                store,
                &crate::config::MachineConfig::load_lenient(),
                &snapshot.agents,
                snapshot.resume_outcomes.as_deref().unwrap_or_default(),
                now,
            )
        });
        if demotion.is_spent(agent, class) {
            AgentStatus::Failed
        } else {
            status
        }
    }

    fn refusals(&self, snapshot: &SidebarSnapshot, now: Timestamp) -> &crate::agents::ParkDemotion {
        if let Some(demotion) = self.demotion.get() {
            return demotion;
        }
        self.refusals.get_or_init(|| {
            // A reader without a store already has fixed evidence in the demotion cell.
            let store = self.store.as_ref().expect("fixed evidence is initialized");
            read_refusals(store, snapshot, now)
        })
    }

    #[cfg(test)]
    pub(crate) fn evidence_built(&self) -> bool {
        self.demotion.get().is_some()
    }
}

fn read_refusals(
    store: &crate::Store,
    snapshot: &SidebarSnapshot,
    now: Timestamp,
) -> crate::agents::ParkDemotion {
    let config = crate::config::MachineConfig::load_lenient();
    let logins =
        crate::agents::RoomLoginSet::resolve(&store.paths().workspace_record, None, &config)
            .with_agents(&snapshot.agents);
    let capacities = ProviderCapacity::read_all(store.runtime_paths(), &logins);
    crate::agents::ParkDemotion::new(&capacities, BTreeSet::new(), now)
}

pub fn park_demotion(
    store: &crate::Store,
    config: &crate::config::MachineConfig,
    agents: &[AgentState],
    outcomes: &[ResumeOutcome],
    now: Timestamp,
) -> crate::agents::ParkDemotion {
    let logins =
        crate::agents::RoomLoginSet::resolve(&store.paths().workspace_record, None, config)
            .with_agents(agents);
    park_demotion_for_logins(
        |_| false,
        Some(store),
        store.runtime_paths(),
        &config.resume,
        &logins,
        agents,
        outcomes,
        now,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the read boundary also carries its caller's per-agent hold decision"
)]
pub(crate) fn park_demotion_for_logins(
    deferred: impl FnMut(&AgentState) -> bool,
    store: Option<&crate::Store>,
    runtime: &RuntimePaths,
    config: &ResumeConfig,
    logins: &crate::agents::RoomLoginSet,
    agents: &[AgentState],
    outcomes: &[ResumeOutcome],
    now: Timestamp,
) -> crate::agents::ParkDemotion {
    let capacities = ProviderCapacity::read_all(runtime, logins);
    crate::agents::ParkDemotion::new(
        &capacities,
        exhausted_parks(deferred, store, agents, outcomes, runtime, config),
        now,
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoContinueRequest {
    pub workspace_id: WorkspaceId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub pane_id: PaneId,
    pub message_id: Option<MessageId>,
    pub parked_since: Timestamp,
    pub text: String,
    pub reason: String,
    pub label: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_prompt_at: Option<Option<Timestamp>>,
}

fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl AutoContinueRequest {
    pub fn delivery_gate(&self) -> DeliveryGate {
        match self.reason.as_str() {
            "budget_day_reset" | "budget_month_reset" => DeliveryGate::Done,
            _ => DeliveryGate::Resume,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ParkRecord {
    kind: ParkKind,
    parked_at_activity: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attempts_since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_nudge_at: Option<Timestamp>,
    #[serde(default)]
    retries: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "park")]
enum ParkKind {
    RateLimit { deadline: Timestamp },
    Overloaded { overloaded_at: Timestamp },
    Budget { deadline: Timestamp },
    BudgetMonth { deadline: Timestamp },
}

impl ParkKind {
    fn reason(&self) -> &'static str {
        match self {
            Self::RateLimit { .. } => "rate_limit_window_reset",
            Self::Overloaded { .. } => "overloaded_backoff_retry",
            Self::Budget { .. } => "budget_day_reset",
            Self::BudgetMonth { .. } => "budget_month_reset",
        }
    }

    fn budget(deadline: Timestamp, window: crate::agents::BudgetWindow) -> Self {
        if window == crate::agents::BudgetWindow::Month {
            Self::BudgetMonth { deadline }
        } else {
            Self::Budget { deadline }
        }
    }

    fn is_budget(&self) -> bool {
        matches!(self, Self::Budget { .. } | Self::BudgetMonth { .. })
    }
}

fn resume_park(
    agent: &AgentState,
    capacity: Option<&ProviderCapacity>,
    now: Timestamp,
) -> Option<ParkKind> {
    if agent.is_provider_subagent() || agent.agent_id.is_empty() {
        return None;
    }
    let (class, error) = agent.displayed_turn_error(now)?;
    match class {
        TurnErrorClass::PausedRateLimit | TurnErrorClass::PausedSpendLimit => {
            let deadline = agent.limit_refill(capacity, agent.current_model(), now)?;
            Some(ParkKind::RateLimit { deadline })
        }
        TurnErrorClass::PausedOverloaded => Some(ParkKind::Overloaded {
            overloaded_at: error.at,
        }),
        TurnErrorClass::Unknown | TurnErrorClass::Failed | TurnErrorClass::NotEntitled => None,
    }
}

pub(crate) fn resume_gate_recovered(
    runtime: &RuntimePaths,
    agent: &AgentState,
    now: Timestamp,
) -> bool {
    if agent.effective_status(now) != crate::agents::AgentStatus::Paused {
        return false;
    }
    if let Some(park) = agent.budget_park.as_ref() {
        return park.resets_at.is_some_and(|resets_at| now >= resets_at);
    }
    let capacity = ProviderCapacity::read(runtime, &agent.login_key());
    if capacity
        .as_ref()
        .is_some_and(|capacity| capacity.refused(agent, AgentStatus::Paused, now).is_some())
    {
        return false;
    }
    match resume_park(agent, capacity.as_ref(), now) {
        Some(ParkKind::Overloaded { .. }) => true,
        Some(_) => false,
        None => limit_marker_active(agent, now) && limit_recovered(capacity.as_ref(), agent, now),
    }
}

pub(crate) fn resume_parked(
    mut deferred: impl FnMut(&AgentState) -> bool,
    store: Option<&crate::Store>,
    snapshot: &SidebarSnapshot,
    runtime: &RuntimePaths,
    logins: &crate::agents::RoomLoginSet,
    config: &ResumeConfig,
) {
    if !config.auto_continue {
        return;
    }
    let text = config.auto_continue_text.trim();
    let now = snapshot.now;
    let resume_messages = read_resume_messages(
        store,
        snapshot.resume_outcomes.as_deref().unwrap_or_default(),
    );
    let provider_capacities = ProviderCapacity::read_all(runtime, logins);
    let ctx = FireContext {
        snapshot,
        runtime,
        now,
        text,
        config,
        resume_messages: &resume_messages,
    };
    for agent in snapshot.agents.iter() {
        if agent.is_provider_subagent() || agent.agent_id.is_empty() {
            continue;
        }
        if deferred(agent) {
            continue;
        }
        let path = park_record_path(runtime, &agent.kind, &agent.agent_id);
        if let Some(park) = agent.budget_park.as_ref() {
            if let Some(deadline) = park.resets_at {
                arm_park(
                    &path,
                    ParkKind::budget(deadline, park.reset_window.unwrap_or(park.window)),
                    agent.last_activity,
                );
                fire_if_due(agent, &path, ctx);
            }
            continue;
        }
        if cached_park(&path).is_some_and(|record| {
            matches!(
                record.kind,
                ParkKind::Budget { deadline } | ParkKind::BudgetMonth { deadline }
                    if now >= deadline
            )
        }) {
            fire_if_due(agent, &path, ctx);
            continue;
        }
        clear_budget_park(runtime, &agent.kind, &agent.agent_id);
        let capacity = provider_capacities.get(&agent.login_key());
        if capacity.is_some_and(|capacity| {
            capacity
                .refused(agent, agent.effective_status(now), now)
                .is_some()
        }) {
            if cached_park(&path).is_some() && read_park(&path).is_some() {
                remove_park(&path);
            }
            continue;
        }
        if let Some(record) = cached_park(&path)
            && !record.kind.is_budget()
            && !still_parked(&record, agent.last_activity)
        {
            let turn_error = agent.displayed_turn_error(now);
            if matches!(agent.status, AgentStatus::Running | AgentStatus::Failed)
                && turn_error.is_none()
            {
                continue;
            }
            if rebased_record(record, agent, &resume_messages, now).is_some()
                && let Some(record) = read_park(&path)
                    .and_then(|record| rebased_record(record, agent, &resume_messages, now))
            {
                write_park(&path, &record);
            }
        }
        if let Some(kind) = resume_park(agent, capacity, now) {
            arm_park(&path, kind, agent.last_activity);
            fire_if_due(agent, &path, ctx);
        } else if limit_marker_active(agent, now) {
            if cached_park(&path).is_none()
                && limit_recovered(capacity, agent, now)
                && !recent_resume_attempt(&resume_messages, agent, now)
            {
                arm_park(
                    &path,
                    ParkKind::RateLimit { deadline: now },
                    agent.last_activity,
                );
            }
            fire_if_due(agent, &path, ctx);
        } else if capacity_recovered(capacity, agent, now) {
            if cached_park(&path).is_some() && read_park(&path).is_some() {
                remove_park(&path);
            }
        } else {
            fire_if_due(agent, &path, ctx);
        }
    }
}

fn rebased_record(
    mut record: ParkRecord,
    agent: &AgentState,
    resume_messages: &[ResumeOutcome],
    now: Timestamp,
) -> Option<ParkRecord> {
    if record.kind.is_budget()
        || still_parked(&record, agent.last_activity)
        || !agent
            .displayed_turn_error(now)
            .is_some_and(|(class, _)| match &record.kind {
                ParkKind::RateLimit { .. } => class.is_limit(),
                ParkKind::Overloaded { .. } => class == TurnErrorClass::PausedOverloaded,
                ParkKind::Budget { .. } | ParkKind::BudgetMonth { .. } => false,
            })
    {
        return None;
    }
    let message = latest_resume_message(resume_messages, agent, &record)?;
    if !nudged_turn_made_no_progress(agent, message.enqueued_at) {
        return None;
    }
    record
        .attempts_since
        .get_or_insert(record.parked_at_activity);
    record.parked_at_activity = agent.last_activity;
    Some(record)
}

fn nudged_turn_made_no_progress(agent: &AgentState, enqueued_at: Timestamp) -> bool {
    let started_at = agent.turn_started_at.unwrap_or(enqueued_at);
    agent
        .last_tool_at
        .is_none_or(|tool_at| tool_at <= enqueued_at || tool_at < started_at)
}

pub(crate) fn exhausted_parks(
    mut deferred: impl FnMut(&AgentState) -> bool,
    store: Option<&crate::Store>,
    agents: &[AgentState],
    outcomes: &[ResumeOutcome],
    runtime: &RuntimePaths,
    config: &ResumeConfig,
) -> BTreeSet<(AgentKind, AgentSessionId)> {
    let mut exhausted = BTreeSet::new();
    if !config.auto_continue {
        PROJECTED_PARKS.with_borrow_mut(BTreeMap::clear);
        return exhausted;
    }
    let resume_messages = read_resume_messages(store, outcomes);
    let needed: BTreeSet<_> = agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent() && !agent.agent_id.is_empty())
        .map(|agent| park_record_path(runtime, &agent.kind, &agent.agent_id))
        .collect();
    PROJECTED_PARKS.with_borrow_mut(|memo| memo.retain(|path, _| needed.contains(path)));
    for agent in agents {
        if agent.is_provider_subagent() || agent.agent_id.is_empty() {
            continue;
        }
        let path = park_record_path(runtime, &agent.kind, &agent.agent_id);
        let Some(record) = projected_park(&path, deferred(agent)) else {
            continue;
        };
        if !still_parked(&record, agent.last_activity) {
            continue;
        }
        if latest_resume_message(&resume_messages, agent, &record)
            .is_some_and(|message| message.status == MessageStatus::Delivered)
        {
            continue;
        }
        if evidenced_attempts(&resume_messages, agent, &record) >= config.auto_continue_max_retries
        {
            exhausted.insert((agent.kind.clone(), agent.agent_id.clone()));
        }
    }
    exhausted
}

thread_local! {
    static PROJECTED_PARKS: RefCell<BTreeMap<PathBuf, Option<ParkRecord>>> = RefCell::default();
    static PARSED_PARKS: KeyedParseCache<ParkRecord> = KeyedParseCache::default();
}

fn projected_park(path: &Path, deferred: bool) -> Option<ParkRecord> {
    PROJECTED_PARKS.with_borrow_mut(|memo| {
        if deferred {
            return memo.get(path).cloned().flatten();
        }
        let raw = cached_park(path);
        memo.insert(path.to_owned(), raw.clone());
        raw
    })
}

fn capacity_recovered(
    capacity: Option<&ProviderCapacity>,
    agent: &AgentState,
    now: Timestamp,
) -> bool {
    let model = agent.current_model();
    let read_since_marker = |capacity: &ProviderCapacity| {
        agent
            .displayed_turn_error(now)
            .is_none_or(|(_, marker)| capacity.read_since(model, marker.at) != Some(false))
    };
    capacity.is_some_and(|capacity| {
        capacity.subscription_budget_available_for_model(now, model) && read_since_marker(capacity)
    })
}

fn limit_recovered(
    capacity: Option<&ProviderCapacity>,
    agent: &AgentState,
    now: Timestamp,
) -> bool {
    capacity_recovered(capacity, agent, now)
        || agent.stated_refill_lifted(capacity, agent.current_model(), now)
}

pub(crate) fn limit_marker_active(agent: &AgentState, now: Timestamp) -> bool {
    agent
        .displayed_turn_error(now)
        .is_some_and(|(class, _)| class.is_limit())
}

fn arm_park(path: &Path, kind: ParkKind, last_activity: Timestamp) {
    let prior = cached_park(path);
    if prior.as_ref() == Some(&armed_record(prior.as_ref(), kind.clone(), last_activity)) {
        return;
    }
    let prior = read_park(path);
    let next = armed_record(prior.as_ref(), kind, last_activity);
    if prior.as_ref() != Some(&next) {
        write_park(path, &next);
    }
}

fn armed_record(
    prior: Option<&ParkRecord>,
    kind: ParkKind,
    last_activity: Timestamp,
) -> ParkRecord {
    let carry = prior
        .filter(|record| {
            record.parked_at_activity >= last_activity && same_park_class(&record.kind, &kind)
        })
        .map(|record| {
            (
                record.parked_at_activity,
                record.attempts_since,
                record.last_nudge_at,
                record.retries,
            )
        });
    let (parked_at_activity, attempts_since, last_nudge_at, retries) =
        carry.unwrap_or((last_activity, None, None, 0));
    ParkRecord {
        kind,
        parked_at_activity,
        attempts_since,
        last_nudge_at,
        retries,
    }
}

fn same_park_class(left: &ParkKind, right: &ParkKind) -> bool {
    matches!(
        (left, right),
        (ParkKind::RateLimit { .. }, ParkKind::RateLimit { .. })
            | (ParkKind::Overloaded { .. }, ParkKind::Overloaded { .. })
    ) || (left.is_budget() && right.is_budget())
}

#[derive(Clone, Copy)]
struct FireContext<'a> {
    snapshot: &'a SidebarSnapshot,
    runtime: &'a RuntimePaths,
    now: Timestamp,
    text: &'a str,
    config: &'a ResumeConfig,
    resume_messages: &'a [ResumeOutcome],
}

fn fire_if_due(agent: &AgentState, path: &Path, ctx: FireContext<'_>) {
    if cached_park(path).is_none_or(|record| park_action(&record, agent, ctx).is_none()) {
        return;
    }
    let Some(record) = read_park(path) else {
        return;
    };
    let Some(action) = park_action(&record, agent, ctx) else {
        return;
    };
    let ParkAction::Nudge {
        pane_id,
        retry_message_id,
    } = action
    else {
        remove_park(path);
        return;
    };
    let peers = crate::address::addressable_agents(ctx.snapshot);
    let request = AutoContinueRequest {
        workspace_id: ctx.runtime.workspace_id.clone(),
        kind: agent.kind.clone(),
        agent_id: agent.agent_id.clone(),
        pane_id,
        message_id: retry_message_id,
        parked_since: record.parked_at_activity,
        text: ctx.text.to_owned(),
        reason: record.kind.reason().to_owned(),
        label: Some(crate::address::agent_handle(agent, &peers, false)),
        last_prompt_at: Some(agent.last_prompt_at),
    };
    if !spawn_auto_continue(ctx.runtime, &request) {
        return;
    }
    write_park(path, &nudged_record(record, ctx.now));
}

enum ParkAction {
    Clear,
    Nudge {
        pane_id: PaneId,
        retry_message_id: Option<MessageId>,
    },
}

fn park_action(
    record: &ParkRecord,
    agent: &AgentState,
    ctx: FireContext<'_>,
) -> Option<ParkAction> {
    if !still_parked(record, agent.last_activity) {
        return Some(ParkAction::Clear);
    }
    let retry_message_id =
        if let Some(message) = latest_resume_message(ctx.resume_messages, agent, record) {
            match message.status {
                MessageStatus::Delivered => {
                    return Some(ParkAction::Clear);
                }
                MessageStatus::Queued | MessageStatus::Claimed => Some(message.message_id.clone()),
                MessageStatus::Sent
                | MessageStatus::TimedOut
                | MessageStatus::Errored
                | MessageStatus::Canceled
                | MessageStatus::Abandoned
                | MessageStatus::Expired
                | MessageStatus::Archived => None,
            }
        } else {
            None
        };
    if ctx.text.is_empty() || agent.is_awaiting_input() {
        return None;
    }
    if matches!(record.kind, ParkKind::RateLimit { .. })
        && recent_resume_attempt(ctx.resume_messages, agent, ctx.now)
    {
        return None;
    }
    let attempts = evidenced_attempts(ctx.resume_messages, agent, record);
    let grace = crate::agents::usage_limit_fallback_grace(agent);
    if !nudge_due(record, attempts, ctx.now, ctx.config, grace) {
        return None;
    }
    Some(ParkAction::Nudge {
        pane_id: ctx.snapshot.live_agent_pane(&agent.kind, &agent.agent_id)?,
        retry_message_id,
    })
}

fn still_parked(record: &ParkRecord, last_activity: Timestamp) -> bool {
    last_activity <= record.parked_at_activity
}

fn nudged_record(mut record: ParkRecord, now: Timestamp) -> ParkRecord {
    record.last_nudge_at = Some(now);
    record.retries += 1;
    record
}

fn nudge_due(
    record: &ParkRecord,
    attempts: u32,
    now: Timestamp,
    config: &ResumeConfig,
    grace: Duration,
) -> bool {
    if attempts >= config.auto_continue_max_retries {
        return false;
    }
    match &record.kind {
        ParkKind::RateLimit { deadline }
        | ParkKind::Budget { deadline }
        | ParkKind::BudgetMonth { deadline } => {
            let grace = match record.kind {
                ParkKind::RateLimit { .. } => grace,
                _ => Duration::ZERO,
            };
            deadline.checked_add(grace).is_ok_and(|due| now >= due)
                && record.last_nudge_at.is_none_or(|at| {
                    now.as_second() - at.as_second()
                        >= AUTO_CONTINUE_RETRY_INTERVAL.as_secs() as i64
                })
        }
        ParkKind::Overloaded { overloaded_at } => {
            let anchor = record.last_nudge_at.unwrap_or(*overloaded_at);
            now.as_second() - anchor.as_second()
                >= config.auto_continue_backoff(record.retries).as_secs() as i64
        }
    }
}

fn evidenced_attempts(messages: &[ResumeOutcome], agent: &AgentState, record: &ParkRecord) -> u32 {
    let since = record.attempts_since.unwrap_or(record.parked_at_activity);
    let count = messages
        .iter()
        .filter(|message| {
            was_attempted(message)
                && same_agent_card(message, agent)
                && message.enqueued_at >= since
        })
        .map(|message| message.message_id.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    count.min(u32::MAX as usize) as u32
}

fn recent_resume_attempt(messages: &[ResumeOutcome], agent: &AgentState, now: Timestamp) -> bool {
    messages.iter().any(|message| {
        was_attempted(message)
            && same_agent_card(message, agent)
            && now.duration_since(message.enqueued_at)
                < jiff::SignedDuration::from_secs(AUTO_CONTINUE_RETRY_INTERVAL.as_secs() as i64)
    })
}

fn was_attempted(message: &ResumeOutcome) -> bool {
    message.status != MessageStatus::Canceled
}

fn same_agent_card(message: &ResumeOutcome, agent: &AgentState) -> bool {
    AgentCardRef::new(
        &message.kind,
        &message.agent_id,
        message.agent_name.as_deref(),
    )
    .matches(agent.card_ref())
}

fn read_resume_messages(
    store: Option<&crate::store::Store>,
    outcomes: &[ResumeOutcome],
) -> Vec<ResumeOutcome> {
    let mut messages = outcomes.to_vec();
    let Some(store) = store else {
        return messages;
    };
    messages.extend(
        crate::store::message::cached_messages(store.paths(), false)
            .iter()
            .filter(|record| {
                record.gate == DeliveryGate::Resume && record.body == MessageBody::Prompt
            })
            .map(|record| ResumeOutcome {
                message_id: record.message_id.clone(),
                kind: record.kind.clone(),
                agent_id: record.agent_id.clone(),
                agent_name: record.agent_name.clone(),
                status: record.status,
                enqueued_at: record.enqueued_at,
                updated_at: record.updated_at,
            }),
    );
    messages
}

fn latest_resume_message<'a>(
    messages: &'a [ResumeOutcome],
    agent: &AgentState,
    record: &ParkRecord,
) -> Option<&'a ResumeOutcome> {
    messages
        .iter()
        .filter(|message| {
            same_agent_card(message, agent) && message.enqueued_at >= record.parked_at_activity
        })
        .max_by(|left, right| {
            left.enqueued_at
                .cmp(&right.enqueued_at)
                .then_with(|| left.updated_at.cmp(&right.updated_at))
                .then_with(|| left.message_id.as_str().cmp(right.message_id.as_str()))
        })
}

fn read_park(path: &Path) -> Option<ParkRecord> {
    #[cfg(any(test, feature = "testkit"))]
    crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::ParkRead);
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn cached_park(path: &Path) -> Option<ParkRecord> {
    PARSED_PARKS.with(|cache| {
        cache
            .read_json(path)
            .ok()
            .flatten()
            .map(|value| (*value).clone())
    })
}

fn write_park(path: &Path, record: &ParkRecord) {
    if let Err(err) = write_temp_then_rename_cache(path, record) {
        tracing::warn!(
            tags.operation = "auto_continue.write_park",
            error = &err as &dyn std::error::Error,
            "sidebar: failed to record resumable park",
        );
    }
}

fn remove_park(path: &Path) {
    let _ = std::fs::remove_file(path);
}

fn park_record_path(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> PathBuf {
    runtime.lane_path(format!(
        "auto-continue.{}.json",
        crate::store::sidecar::digest(kind.as_str(), agent_id.as_str())
    ))
}

pub(super) fn arm_budget_park(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    deadline: Timestamp,
    last_activity: Timestamp,
    window: crate::agents::BudgetWindow,
) {
    arm_park(
        &park_record_path(runtime, kind, agent_id),
        ParkKind::budget(deadline, window),
        last_activity,
    );
}

pub(crate) fn park_episode_open(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    parked_since: Timestamp,
) -> bool {
    let path = park_record_path(runtime, kind, agent_id);
    let Ok(bytes) = std::fs::read(&path) else {
        return path.exists();
    };
    serde_json::from_slice::<ParkRecord>(&bytes).map_or(true, |record| {
        record.attempts_since.unwrap_or(record.parked_at_activity) <= parked_since
    })
}

pub fn clear_budget_park(runtime: &RuntimePaths, kind: &AgentKind, agent_id: &AgentSessionId) {
    let path = park_record_path(runtime, kind, agent_id);
    if !cached_park(&path).is_some_and(|record| record.kind.is_budget()) {
        return;
    }
    if read_park(&path).is_some_and(|record| record.kind.is_budget()) {
        remove_park(&path);
    }
}

#[cfg(test)]
pub(crate) fn arm_test_park(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    last_activity: Timestamp,
) {
    arm_budget_park(
        runtime,
        kind,
        agent_id,
        last_activity,
        last_activity,
        crate::agents::BudgetWindow::Session,
    );
}

#[cfg(test)]
pub(crate) fn budget_park_armed(
    runtime: &RuntimePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
) -> bool {
    read_park(&park_record_path(runtime, kind, agent_id))
        .is_some_and(|record| record.kind.is_budget())
}

fn spawn_auto_continue(runtime: &RuntimePaths, request: &AutoContinueRequest) -> bool {
    let args = crate::child_process::agent_helper_argv("auto-continue", request);
    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        workspace = %runtime.workspace_id,
        kind = %request.kind,
        reason = request.reason.as_str(),
        "sidebar: auto-continuing parked agent",
    );
    if let Err(err) =
        crate::child_process::spawn_detached_rimz(runtime, args, "agent-auto-continue")
    {
        tracing::debug!(
            workspace = %runtime.workspace_id,
            tags.operation = "auto_continue.spawn",
            error = &err as &dyn std::error::Error,
            "sidebar: failed to spawn agent auto-continue",
        );
        return false;
    }
    true
}

#[cfg(test)]
mod tests;
