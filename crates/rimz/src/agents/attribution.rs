//! Durable agent and model effort attribution for one room scope.
//!
//! Identity, tool calls, and compactions come from the audit rollup; tokens and
//! dollars come from provider transcripts through the shared price book; active
//! time comes from runtime sidecars and can become unavailable after GC. A member's
//! tokens and dollars cover its seat and every subagent it spawned; the subagent
//! breakdown groups that spend by task, and model rows split the same all-in spend
//! by the transcript's model id. Records enter the seat fold only within their
//! stamped checkout's current lifetime and on the scope branch; children follow admitted parents.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Serialize;

use crate::ids::{AgentKind, AgentSessionId, LaneName, PaneId};
use crate::transcript::{EntryOrigin, TranscriptEntry, TranscriptKind};

use super::{AgentState, pricing, spending};

pub use super::spending::EffortTokens as TokenSplit;

const ATTRIBUTION_SCHEMA: u8 = 10;
const SUBAGENT_TYPE_MAX_CHARS: usize = 24;

/// Estimated active seconds by provider session.
pub type ActiveSecs = BTreeMap<(AgentKind, AgentSessionId), u64>;

/// Sum retained active-time credit for the supplied seat records.
pub fn seat_active_secs<'a>(
    records: impl IntoIterator<Item = &'a AgentState>,
    active_secs: &ActiveSecs,
) -> Option<u64> {
    records
        .into_iter()
        .filter_map(|agent| {
            active_secs
                .get(&(agent.kind.clone(), agent.agent_id.clone()))
                .copied()
        })
        .reduce(u64::saturating_add)
}

/// Current lane lifetimes, resolved once from a report's full record set.
pub struct LaneLifetimes {
    by_path: HashMap<PathBuf, LaneLifetime>,
}

pub enum LaneLifetime {
    Unbounded,
    Removed,
    Since(Timestamp),
    Unreadable { reason: String },
}

impl LaneLifetimes {
    /// The map must cover every stamped checkout in the report's record set.
    pub fn new(by_path: HashMap<PathBuf, LaneLifetime>) -> Self {
        Self { by_path }
    }

    pub fn unreadable(&self) -> impl Iterator<Item = (&Path, &str)> {
        let mut unreadable = self
            .by_path
            .iter()
            .filter_map(|(path, lifetime)| match lifetime {
                LaneLifetime::Unreadable { reason } => Some((path.as_path(), reason.as_str())),
                _ => None,
            })
            .collect::<Vec<_>>();
        unreadable.sort_unstable_by_key(|(path, _)| *path);
        unreadable.into_iter()
    }

    pub fn common_since(&self, roots: &[&AgentState]) -> Option<Timestamp> {
        let path = roots.first()?.lane_path()?;
        if !roots.iter().all(|root| root.lane_path() == Some(path)) {
            return None;
        }
        match self.by_path.get(Path::new(path)) {
            Some(LaneLifetime::Since(since)) => Some(*since),
            _ => None,
        }
    }

    fn admits(&self, record: &AgentState) -> bool {
        let Some(path) = record.lane_path() else {
            return true;
        };
        match self.by_path.get(Path::new(path)) {
            Some(LaneLifetime::Unbounded) => true,
            Some(LaneLifetime::Since(since)) => record.registered_at.is_some_and(|at| at >= *since),
            Some(LaneLifetime::Removed | LaneLifetime::Unreadable { .. }) | None => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Attribution {
    pub schema: u8,
    pub generated_at: Timestamp,
    pub rimz_version: String,
    pub scope: AttributionScope,
    pub groups: Vec<AttributionGroup>,
    pub models: Vec<ModelStat>,
    pub totals: EffortTotals,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct AttributionScope {
    pub selector: Option<String>,
    pub channel: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub since: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AttributionGroup {
    pub team: Option<TeamRef>,
    pub totals: EffortTotals,
    pub members: Vec<AttributionMember>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TeamRef {
    pub name: String,
    pub roles: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AttributionMember {
    pub handle: String,
    pub role: Option<String>,
    #[serde(skip)]
    pub profile: Option<String>,
    pub name: Option<String>,
    pub kind: AgentKind,
    pub provider: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub fast: bool,
    pub presence: Presence,
    pub me: bool,
    pub launch_ordinal: Option<u32>,
    pub sessions: u32,
    pub registered_at: Option<Timestamp>,
    pub last_activity: Timestamp,
    pub active_secs: Option<u64>,
    pub asks: u64,
    pub asks_answered: u64,
    pub tool_calls: u64,
    pub compactions: u32,
    pub messages: MessageCounts,
    pub tokens: TokenSplit,
    pub cost_usd: Option<f64>,
    pub subagents: Vec<SubagentStat>,
    pub models: Vec<ModelStat>,
}

impl AttributionMember {
    fn has_contribution(&self) -> bool {
        self.active_secs.unwrap_or(0) > 0
            || self.asks > 0
            || self.tool_calls > 0
            || self.compactions > 0
            || self.messages != MessageCounts::default()
            || self.tokens != TokenSplit::default()
            || self.cost_usd.is_some()
            || !self.subagents.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MessageCounts {
    pub from_user: u64,
    pub from_teammates: u64,
    pub to_teammates: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SubagentStat {
    pub task: Option<String>,
    pub count: u32,
    pub fast: bool,
    pub cost_usd: Option<f64>,
    pub active_secs: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelStat {
    pub model: Option<String>,
    pub tokens: TokenSplit,
    pub cost_usd: Option<f64>,
    pub tokens_per_sec: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct EffortTotals {
    pub agents: u32,
    pub active_secs: Option<u64>,
    pub wall_clock_secs: u64,
    pub cost_usd: Option<f64>,
    pub asks: u64,
    pub asks_answered: u64,
    pub tool_calls: u64,
    pub compactions: u32,
    pub messages: MessageCounts,
    pub tokens: TokenSplit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Presence {
    Live,
    Exited,
}

pub struct AttributionRequest<'a> {
    pub agents: &'a [&'a AgentState],
    pub lifetimes: &'a LaneLifetimes,
    pub peers: &'a [&'a AgentState],
    pub subagents: &'a [&'a AgentState],
    pub transcript: &'a [TranscriptEntry],
    pub me: Option<&'a AgentSessionId>,
    pub active_secs: &'a ActiveSecs,
    pub pricing_cache_path: &'a Path,
    pub require_contribution: bool,
    pub scope: AttributionScope,
    pub now: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Slot {
    Role { team: String, role: String },
    Cohort { group: String, ordinal: u32 },
    Name(String),
    Launch(AgentSessionId),
    Pane(PaneId),
    Session(AgentSessionId),
    Orphan(Box<Slot>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SlotKey {
    channel: Option<LaneName>,
    kind: AgentKind,
    slot: Slot,
}

struct FoldedMember {
    channel: Option<LaneName>,
    team: Option<String>,
    attribution: AttributionMember,
    models: BTreeMap<Option<String>, spending::SlotEffort>,
    opened_turn: bool,
}

pub fn build(request: AttributionRequest<'_>) -> Attribution {
    let folded = fold_seats(
        request.agents,
        request.lifetimes,
        request.scope.branch.as_deref(),
    );
    let peer_representatives = representatives(request.peers);
    let conversation_counts = conversation_counts(request.transcript);
    let prices = pricing::cached_book(request.pricing_cache_path);

    let mut members = folded
        .into_iter()
        .filter_map(|(slot, records)| {
            let seat = split_seat_records(&records);
            if seat.identity.is_empty() {
                return None;
            }
            let newest_seat = newest(&seat.identity);
            let team = newest_seat.and_then(|agent| agent.team.clone());
            let opened_turn = seat
                .identity
                .iter()
                .any(|agent| agent.turn_started_at.is_some());
            let (member, models) = member(
                &seat,
                &peer_representatives,
                &request,
                &prices,
                &conversation_counts,
            );
            Some(FoldedMember {
                channel: slot.channel,
                team,
                attribution: member,
                models,
                opened_turn,
            })
        })
        .collect::<Vec<_>>();
    credit_sent_messages(&mut members, request.transcript);
    members.retain(|member| {
        member.attribution.has_contribution()
            || (member.opened_turn && !request.require_contribution)
    });
    members.sort_by(|left, right| member_order(&left.attribution, &right.attribution));

    let mut by_team = BTreeMap::<String, Vec<AttributionMember>>::new();
    let mut other = Vec::new();
    let mut models = BTreeMap::<Option<String>, spending::SlotEffort>::new();
    for member in members {
        for (model, effort) in member.models {
            models.entry(model).or_default().add_assign(effort);
        }
        match member.team {
            Some(team) => by_team.entry(team).or_default().push(member.attribution),
            None => other.push(member.attribution),
        }
    }

    let mut groups = by_team
        .into_iter()
        .map(|(name, members)| {
            let roles = members
                .iter()
                .filter_map(|member| member.role.clone())
                .fold(Vec::new(), |mut roles, role| {
                    if !roles.contains(&role) {
                        roles.push(role);
                    }
                    roles
                });
            AttributionGroup {
                team: Some(TeamRef { name, roles }),
                totals: totals(&members),
                members,
            }
        })
        .collect::<Vec<_>>();
    if !other.is_empty() {
        groups.push(AttributionGroup {
            team: None,
            totals: totals(&other),
            members: other,
        });
    }

    let all_members = groups
        .iter()
        .flat_map(|group| group.members.iter())
        .collect::<Vec<_>>();
    let totals = totals_from_refs(&all_members);
    Attribution {
        schema: ATTRIBUTION_SCHEMA,
        generated_at: request.now,
        rimz_version: crate::build_id::VERSION.to_owned(),
        scope: request.scope,
        groups,
        models: model_stats(models),
        totals,
    }
}

fn slot(agent: &AgentState) -> SlotKey {
    let slot = match (
        agent.team.as_deref().filter(|value| !value.is_empty()),
        agent.role.as_deref().filter(|value| !value.is_empty()),
    ) {
        (Some(team), Some(role)) => Slot::Role {
            team: team.to_owned(),
            role: role.to_owned(),
        },
        _ => match (
            agent
                .launch_group
                .as_deref()
                .filter(|value| !value.is_empty()),
            agent.launch_ordinal,
        ) {
            (Some(group), Some(ordinal)) => Slot::Cohort {
                group: group.to_owned(),
                ordinal,
            },
            _ if agent.name_explicit => agent
                .name
                .clone()
                .map(Slot::Name)
                .unwrap_or_else(|| fallback_slot(agent)),
            _ => fallback_slot(agent),
        },
    };
    SlotKey {
        channel: agent.lane_name(),
        kind: agent.kind.clone(),
        slot,
    }
}

fn fallback_slot(agent: &AgentState) -> Slot {
    if let Some(launch) = &agent.launch_id {
        return Slot::Launch(launch.clone());
    }
    agent
        .pane
        .as_ref()
        .map(|pane| Slot::Pane(pane.pane_id.clone()))
        .unwrap_or_else(|| Slot::Session(agent.agent_id.clone()))
}

/// The record each launch takes its slot from: its earliest session. A swap can change the
/// pane and the provider, and `/clear` drops an explicit name, so a later session's own
/// slot can differ.
struct LaunchRoots<'a> {
    by_launch: HashMap<&'a AgentSessionId, &'a AgentState>,
}

impl<'a> LaunchRoots<'a> {
    fn new(agents: &[&'a AgentState]) -> Self {
        let mut by_launch = HashMap::<&AgentSessionId, &AgentState>::new();
        for &agent in agents {
            let Some(launch) = &agent.launch_id else {
                continue;
            };
            let root = by_launch.entry(launch).or_insert(agent);
            if (agent.epoch, agent.registered_at) < (root.epoch, root.registered_at) {
                *root = agent;
            }
        }
        // A launch whose earliest row is above epoch 0 can be a swap of a session
        // that had no launch id, whose session id it took. At epoch 0, a same-kind
        // session with that id is the hand-started root of a linked `/clear`
        // successor, while another kind's session is an unrelated collision. A row
        // that never stood is no session: a resume raises a launch past epoch 0 too.
        for &agent in agents
            .iter()
            .filter(|agent| agent.launch_id.is_none() && agent.stands())
        {
            if let Some(root) = by_launch.get_mut(&agent.agent_id)
                && (root.epoch > 0 || root.kind == agent.kind)
            {
                *root = agent;
            }
        }
        Self { by_launch }
    }

    fn slot(&self, agent: &AgentState) -> SlotKey {
        slot(
            agent
                .launch_id
                .as_ref()
                .and_then(|launch| self.by_launch.get(launch).copied())
                .unwrap_or(agent),
        )
    }
}

fn fold<'a>(agents: &[&'a AgentState]) -> Vec<(SlotKey, Vec<&'a AgentState>)> {
    let roots = LaunchRoots::new(agents);
    let mut slots = HashMap::<SlotKey, Vec<&AgentState>>::new();
    for &agent in agents {
        slots.entry(roots.slot(agent)).or_default().push(agent);
    }
    let mut slots = slots.into_iter().collect::<Vec<_>>();
    for (_, records) in &mut slots {
        records.sort_by_key(|agent| (agent.registered_at, agent.last_activity));
    }
    slots
}

/// Fold each pane-backed child record into the durable seat that launched it.
/// Orphaned children retain their continuation slot in a separate namespace;
/// attribution drops slots that contain no parent identity.
fn fold_seats<'a>(
    agents: &[&'a AgentState],
    lifetimes: &LaneLifetimes,
    branch: Option<&str>,
) -> Vec<(SlotKey, Vec<&'a AgentState>)> {
    let (children, parents): (Vec<_>, Vec<_>) = agents
        .iter()
        .copied()
        .filter(|agent| lifetimes.admits(agent) && !is_unstood_swap(agent))
        .filter(|agent| {
            agent.is_launched_child()
                || branch.is_none_or(|branch| agent.worktree_branches.contains(branch))
        })
        .partition(|agent| agent.is_launched_child());
    let mut slots = fold(&parents).into_iter().collect::<HashMap<_, _>>();
    let parent_roots = LaunchRoots::new(&parents);
    let child_roots = LaunchRoots::new(&children);
    for child in children {
        let parent = parents
            .iter()
            .copied()
            .find(|parent| is_launched_child_of(child, parent));
        let key = match parent {
            Some(parent) => parent_roots.slot(parent),
            None => {
                let mut key = child_roots.slot(child);
                key.slot = Slot::Orphan(Box::new(key.slot));
                key
            }
        };
        slots.entry(key).or_default().push(child);
    }
    let mut slots = slots.into_iter().collect::<Vec<_>>();
    for (_, records) in &mut slots {
        records.sort_by_key(|agent| (agent.registered_at, agent.last_activity));
    }
    slots
}

/// A swap's reservation before it binds, or after it failed unbound: no session of the launch.
fn is_unstood_swap(agent: &AgentState) -> bool {
    agent.epoch > 0 && !agent.stands()
}

fn is_launched_child_of(child: &AgentState, parent: &AgentState) -> bool {
    child.is_launched_child() && child.parent_is(parent)
}

/// Lifetime records for one seat, including pane-backed children it launched.
pub fn slot_groups<'a>(
    agents: &[&'a AgentState],
    lifetimes: &LaneLifetimes,
) -> Vec<Vec<&'a AgentState>> {
    fold_seats(agents, lifetimes, None)
        .into_iter()
        .map(|(_, records)| records)
        .collect()
}

fn representatives<'a>(peers: &[&'a AgentState]) -> Vec<&'a AgentState> {
    let peers = peers
        .iter()
        .copied()
        .filter(|agent| !is_unstood_swap(agent))
        .collect::<Vec<_>>();
    fold(&peers)
        .into_iter()
        .filter_map(|(_, records)| newest(&records))
        .collect()
}

fn member(
    seat: &SeatRecords<'_>,
    peers: &[&AgentState],
    request: &AttributionRequest<'_>,
    prices: &pricing::PriceBook,
    conversation_counts: &HashMap<(AgentKind, AgentSessionId), ConversationCounts>,
) -> (
    AttributionMember,
    BTreeMap<Option<String>, spending::SlotEffort>,
) {
    // Attribution drops identity-less slots before constructing a member.
    let latest = newest(&seat.identity).expect("folded attribution slot has records");
    let effort = spending::slot_effort_breakdown(
        &seat
            .identity
            .iter()
            .map(|agent| spending::EffortSessionRef::from_state(agent))
            .collect::<Vec<_>>(),
        prices,
    );
    let mut child_slots = fold(&seat.children);
    child_slots.sort_by_key(|(_, records)| {
        let child = newest(records).expect("folded child slot has records");
        (
            child.registered_at,
            child.kind.clone(),
            child.agent_id.clone(),
        )
    });
    let launched_effort = child_slots
        .into_iter()
        .map(|(_, child_records)| {
            let child_effort = spending::slot_effort_breakdown(
                &child_records
                    .iter()
                    .map(|child| spending::EffortSessionRef::from_state(child))
                    .collect::<Vec<_>>(),
                prices,
            );
            (
                newest(&child_records).expect("folded child slot has records"),
                child_effort,
                seat_active_secs(child_records.iter().copied(), request.active_secs),
            )
        })
        .collect::<Vec<_>>();
    let messages = seat
        .identity
        .iter()
        .fold(MessageCounts::default(), |mut total, agent| {
            if let Some(counts) =
                conversation_counts.get(&(agent.kind.clone(), agent.agent_id.clone()))
            {
                total.from_user = total.from_user.saturating_add(counts.messages.from_user);
                total.from_teammates = total
                    .from_teammates
                    .saturating_add(counts.messages.from_teammates);
            }
            total
        });
    let asks = seat.identity.iter().fold(0u64, |total, agent| {
        total.saturating_add(
            conversation_counts
                .get(&(agent.kind.clone(), agent.agent_id.clone()))
                .map_or(0, |counts| counts.asks),
        )
    });
    let asks_answered = seat.identity.iter().fold(0u64, |total, agent| {
        total.saturating_add(
            conversation_counts
                .get(&(agent.kind.clone(), agent.agent_id.clone()))
                .map_or(0, |counts| counts.asks_answered),
        )
    });
    let subagents = subagent_stats(
        &seat.identity,
        request.subagents,
        &effort.subagents,
        &launched_effort,
    );
    let mut total = effort.total;
    let mut models = effort.models;
    for (_, child_effort, _) in launched_effort {
        total.add_assign(child_effort.total);
        for (model, child_model) in child_effort.models {
            models.entry(model).or_default().add_assign(child_model);
        }
    }
    let active_secs = seat_active_secs(
        seat.identity.iter().chain(&seat.children).copied(),
        request.active_secs,
    );
    let attribution = AttributionMember {
        handle: crate::address::agent_handle(latest, peers, false),
        role: latest.role.clone(),
        profile: latest.profile.clone(),
        name: latest.name.clone(),
        kind: latest.kind.clone(),
        provider: super::spec_by_kind(latest.kind.as_str())
            .map(|spec| spec.display_name.to_owned())
            .unwrap_or_else(|| latest.kind.to_string()),
        model: latest.current_model().map(str::to_owned),
        effort: latest
            .context
            .as_ref()
            .and_then(|context| context.effort.clone())
            .or_else(|| latest.effort.clone()),
        presence: if seat.identity.iter().any(|agent| !agent.session_over()) {
            Presence::Live
        } else {
            Presence::Exited
        },
        me: request
            .me
            .is_some_and(|me| seat.identity.iter().any(|agent| &agent.agent_id == me)),
        launch_ordinal: latest.launch_ordinal,
        sessions: u32::try_from(seat.identity.len()).unwrap_or(u32::MAX),
        registered_at: seat
            .identity
            .iter()
            .filter_map(|agent| agent.registered_at)
            .min(),
        last_activity: seat
            .identity
            .iter()
            .map(|agent| agent.last_activity)
            .max()
            .unwrap_or(latest.last_activity),
        active_secs,
        asks,
        asks_answered,
        tool_calls: seat.identity.iter().fold(0u64, |total, agent| {
            total.saturating_add(
                agent
                    .tool_calls
                    .values()
                    .map(|count| u64::from(*count))
                    .sum::<u64>(),
            )
        }),
        compactions: seat.identity.iter().fold(0u32, |total, agent| {
            total.saturating_add(agent.compaction_count)
        }),
        messages,
        tokens: total.tokens,
        cost_usd: total.cost_usd,
        fast: effort.own_fast,
        subagents,
        models: model_stats(models.clone()),
    };
    (attribution, models)
}

struct SeatRecords<'a> {
    identity: Vec<&'a AgentState>,
    children: Vec<&'a AgentState>,
}

fn split_seat_records<'a>(records: &[&'a AgentState]) -> SeatRecords<'a> {
    let identity = records
        .iter()
        .copied()
        .filter(|agent| !agent.is_launched_child())
        .collect::<Vec<_>>();
    let children = records
        .iter()
        .copied()
        .filter(|agent| agent.is_launched_child())
        .collect();
    SeatRecords { identity, children }
}

#[derive(Clone, Copy, Debug, Default)]
struct ConversationCounts {
    asks: u64,
    asks_answered: u64,
    messages: MessageCounts,
}

fn conversation_counts(
    transcript: &[TranscriptEntry],
) -> HashMap<(AgentKind, AgentSessionId), ConversationCounts> {
    let answered = transcript
        .iter()
        .filter(|entry| entry.entry == TranscriptKind::Answer)
        .filter_map(|entry| entry.id.as_ref())
        .collect::<HashSet<_>>();
    let mut counts = HashMap::new();
    for entry in transcript {
        let counts = counts
            .entry((entry.kind.clone(), entry.agent_id.clone()))
            .or_insert_with(ConversationCounts::default);
        match entry.entry {
            TranscriptKind::Prompt => {
                if entry.origin() == EntryOrigin::Human {
                    counts.messages.from_user = counts.messages.from_user.saturating_add(1);
                }
            }
            TranscriptKind::Message => {
                counts.messages.from_teammates = counts.messages.from_teammates.saturating_add(1);
            }
            TranscriptKind::Ask => {
                counts.asks = counts.asks.saturating_add(1);
                if entry.id.as_ref().is_some_and(|id| answered.contains(id)) {
                    counts.asks_answered = counts.asks_answered.saturating_add(1);
                }
            }
            TranscriptKind::SubagentReport
            | TranscriptKind::Wait
            | TranscriptKind::Assistant
            | TranscriptKind::Answer
            | TranscriptKind::Error => {}
        }
    }
    counts
}

fn credit_sent_messages(members: &mut [FoldedMember], transcript: &[TranscriptEntry]) {
    for entry in transcript
        .iter()
        .filter(|entry| entry.entry == TranscriptKind::Message)
    {
        let Some(from) = entry.from.as_deref() else {
            continue;
        };
        let (base, explicit_label) = from
            .split_once('#')
            .map_or((from, None), |(base, label)| (base, Some(label)));
        // Seats can share a handle and lane (a petname reused after an exit): the sender is
        // the one registered last at or before the send.
        let registered_by_send = |member: &FoldedMember| {
            member
                .attribution
                .registered_at
                .filter(|registered| *registered <= entry.at)
        };
        if let Some(member) = members
            .iter_mut()
            .filter(|member| {
                let same_lane = match explicit_label {
                    // A header suffix is the lane's routing name (`root` for trunk).
                    Some(label) => member
                        .channel
                        .as_ref()
                        .is_some_and(|name| name.as_str() == label),
                    None => member.channel == entry.channel,
                };
                super::petname::sender_handle(
                    member.attribution.role.as_deref(),
                    member.attribution.name.as_deref(),
                    &member.attribution.kind,
                ) == base
                    && same_lane
            })
            .max_by(|left, right| {
                registered_by_send(left)
                    .cmp(&registered_by_send(right))
                    .then_with(|| member_order(&right.attribution, &left.attribution))
            })
        {
            member.attribution.messages.to_teammates =
                member.attribution.messages.to_teammates.saturating_add(1);
        }
    }
}

fn subagent_stats(
    records: &[&AgentState],
    subagents: &[&AgentState],
    spend: &BTreeMap<String, spending::SlotEffort>,
    launched: &[(&AgentState, spending::SlotEffortBreakdown, Option<u64>)],
) -> Vec<SubagentStat> {
    let mut children = BTreeMap::<String, Option<String>>::new();
    for child in subagents
        .iter()
        .copied()
        .filter(|child| records.iter().any(|parent| child.parent_is(parent)))
    {
        children.insert(
            child.agent_id.to_string(),
            subagent_type(child.task.as_deref()),
        );
    }
    for child_id in spend.keys() {
        children.entry(child_id.clone()).or_default();
    }

    let mut grouped = BTreeMap::<Option<String>, SubagentStat>::new();
    for (child_id, task) in children {
        let stat = grouped.entry(task.clone()).or_insert_with(|| SubagentStat {
            task,
            count: 0,
            fast: false,
            cost_usd: None,
            active_secs: None,
        });
        stat.count = stat.count.saturating_add(1);
        if let Some(effort) = spend.get(&child_id) {
            stat.cost_usd = spending::sum_optional_cost(stat.cost_usd, effort.cost_usd);
            stat.fast |= effort.fast;
        }
    }
    for (child, effort, active_secs) in launched {
        let task = subagent_type(child.profile.as_deref());
        let stat = grouped.entry(task.clone()).or_insert_with(|| SubagentStat {
            task,
            count: 0,
            fast: false,
            cost_usd: None,
            active_secs: None,
        });
        stat.count = stat.count.saturating_add(1);
        stat.cost_usd = spending::sum_optional_cost(stat.cost_usd, effort.total.cost_usd);
        stat.fast |= effort.total.fast;
        stat.active_secs = match (stat.active_secs, *active_secs) {
            (Some(total), Some(value)) => Some(total.saturating_add(value)),
            (Some(total), None) => Some(total),
            (None, value) => value,
        };
    }
    let mut stats = grouped.into_values().collect::<Vec<_>>();
    stats.sort_by(|left, right| {
        right
            .cost_usd
            .unwrap_or(-1.0)
            .total_cmp(&left.cost_usd.unwrap_or(-1.0))
            .then_with(|| right.count.cmp(&left.count))
            .then_with(|| match (&left.task, &right.task) {
                (Some(left), Some(right)) => left.cmp(right),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            })
    });
    stats
}

fn subagent_type(task: Option<&str>) -> Option<String> {
    let task = task?.trim().to_lowercase();
    (!task.is_empty()
        && task.chars().count() <= SUBAGENT_TYPE_MAX_CHARS
        && task
            .chars()
            .all(|character| !character.is_whitespace() && !character.is_control()))
    .then_some(task)
}

fn model_stats(models: BTreeMap<Option<String>, spending::SlotEffort>) -> Vec<ModelStat> {
    let mut grouped = BTreeMap::<Option<String>, spending::SlotEffort>::new();
    for (model, effort) in models {
        if effort.tokens == TokenSplit::default() && effort.cost_usd.is_none() {
            continue;
        }
        let total = grouped
            .entry(model.filter(|model| !model.trim().is_empty()))
            .or_default();
        total.add_assign(effort);
    }
    let mut stats = grouped
        .into_iter()
        .map(|(model, effort)| ModelStat {
            model,
            tokens: effort.tokens,
            cost_usd: effort.cost_usd,
            tokens_per_sec: effort.tokens_per_sec(),
        })
        .collect::<Vec<_>>();
    stats.sort_by(model_order);
    stats
}

fn model_order(left: &ModelStat, right: &ModelStat) -> Ordering {
    right
        .cost_usd
        .unwrap_or(-1.0)
        .total_cmp(&left.cost_usd.unwrap_or(-1.0))
        .then_with(|| {
            right
                .tokens
                .display_total()
                .cmp(&left.tokens.display_total())
        })
        .then_with(|| match (&left.model, &right.model) {
            (Some(left), Some(right)) => left.cmp(right),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
}

fn newest<'a>(records: &[&'a AgentState]) -> Option<&'a AgentState> {
    records
        .iter()
        .copied()
        .max_by_key(|agent| (agent.last_activity, agent.registered_at))
}

fn member_order(left: &AttributionMember, right: &AttributionMember) -> Ordering {
    left.launch_ordinal
        .unwrap_or(u32::MAX)
        .cmp(&right.launch_ordinal.unwrap_or(u32::MAX))
        .then_with(|| {
            left.registered_at
                .unwrap_or(Timestamp::MAX)
                .cmp(&right.registered_at.unwrap_or(Timestamp::MAX))
        })
        .then_with(|| left.handle.cmp(&right.handle))
}

fn totals(members: &[AttributionMember]) -> EffortTotals {
    totals_from_refs(&members.iter().collect::<Vec<_>>())
}

fn totals_from_refs(members: &[&AttributionMember]) -> EffortTotals {
    let mut totals = EffortTotals {
        agents: u32::try_from(members.len()).unwrap_or(u32::MAX),
        ..EffortTotals::default()
    };
    for member in members {
        totals.active_secs = match (totals.active_secs, member.active_secs) {
            (Some(total), Some(value)) => Some(total.saturating_add(value)),
            (Some(total), None) => Some(total),
            (None, Some(value)) => Some(value),
            (None, None) => None,
        };
        totals.cost_usd = spending::sum_optional_cost(totals.cost_usd, member.cost_usd);
        totals.asks = totals.asks.saturating_add(member.asks);
        totals.asks_answered = totals.asks_answered.saturating_add(member.asks_answered);
        totals.tool_calls = totals.tool_calls.saturating_add(member.tool_calls);
        totals.compactions = totals.compactions.saturating_add(member.compactions);
        totals.messages.from_user = totals
            .messages
            .from_user
            .saturating_add(member.messages.from_user);
        totals.messages.from_teammates = totals
            .messages
            .from_teammates
            .saturating_add(member.messages.from_teammates);
        totals.messages.to_teammates = totals
            .messages
            .to_teammates
            .saturating_add(member.messages.to_teammates);
        totals.tokens.add_assign(member.tokens);
    }
    let started = members
        .iter()
        .filter_map(|member| member.registered_at)
        .min();
    let ended = members.iter().map(|member| member.last_activity).max();
    totals.wall_clock_secs = started
        .zip(ended)
        .map(|(started, ended)| ended.duration_since(started).as_secs().max(0) as u64)
        .unwrap_or(0);
    totals
}

#[cfg(test)]
mod tests;
