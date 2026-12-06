//! Agent-address parsing, rendering, and live pane binding.
//! Owns the launch-instance grouping and lineage projections used by addresses.
//! [`selector`] holds the `agents list` field table, flat row, and `--filter` query.
//!
//! The address grammar is `@<handle>#<channel>` (the canonical handle is the
//! inverse of the parser). Pane binding joins resolved panes to exact lifecycle
//! sessions, provisional launch cards, or sessionless lazy targets.
//!
//! Handles read like Slack. A role handle names a team launch's current
//! conversation (`@coder`); an unclaimed launch card — no registered session and
//! no pane — yields the role to a claimed holder in its lane, and still answers
//! to it while it is the only one there. A
//! *type handle* names a profile to fill — `@<kind>` (`@codex`) or `@<profile>`
//! (`@planner`) — and matches every such agent in the channel; the same handles
//! can also create one (see [`create_mention`]). An
//! *instance handle* names exactly one running agent — an explicit `--name`,
//! `@<kind>-<n>`, `@<petname>`, or a session-id prefix. `@leader` resolves to
//! the live leader seat of the team cohort in scope (never fanning out or
//! creating; see [`resolve_leader`]), `@all` is the broadcast handle, and a
//! pane id (`tmux:%1`, `zellij:terminal_3`) is a precise, sigil-free,
//! channel-agnostic address. The renderer prefers a unique role,
//! then an explicit name, then a non-kind profile, then the kind, then the
//! petname, then an ordinal. Co-resident historical conversations remain
//! audit records, but a pane-bearing snapshot exposes one recipient: only the
//! launch occupant claims live addresses. A session a swap (`restart` or
//! `molt`) replaced yields its explicit name and petname to the launch holder,
//! remaining reachable by its session id and prefix.
//!
//! The channel is the lane the room groups by, named by its one name: an
//! explicit named lane (an in-place team at trunk is the lane of the team), else
//! a worktree's directory, else `main` for trunk. Callers pass the *current*
//! channel; an explicit `#name`, `--channel name`, or `--worktree name` overrides
//! it. A `None` current channel means **all
//! channels** — it never silently narrows to "only worktree-less agents", so
//! addressing the room from a bare directory workspace still reaches every
//! agent.

use std::collections::{BTreeMap, HashMap};

use crate::agents::AgentState;
use crate::agents::petname::{sender_handle, sender_label};
use crate::ids::{AgentKind, AgentSessionId, LaneName, PaneId, TeamInstanceId};
use crate::store::message::{MessageRecord, MessageSender, REPLY_WANTED_MARK};
use crate::store::snapshot::{PaneAgent, SidebarSnapshot, find_agent};

/// Where a command's channel came from; explicit addresses and flags override it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelOrigin {
    Stamped,
    Directory,
    Root,
    Explicit,
}

/// The ambient channel and room identity used by address resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressContext {
    pub channel: Option<LaneName>,
    pub origin: ChannelOrigin,
}

impl AddressContext {
    /// The ambient lane, trunk's own for a root caller.
    pub fn lane(&self) -> Option<LaneSelector> {
        if self.origin == ChannelOrigin::Root {
            return Some(LaneSelector::trunk());
        }
        self.channel.clone().map(LaneSelector::named)
    }
}

/// A lane named by user input (`#name`, `--channel`, a listing filter) or by a
/// record's lane string: trunk's own lane, or a lane name.
///
/// [`LaneSelector::parse`] is the one place such a string becomes a lane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneSelector {
    trunk: bool,
    name: Option<LaneName>,
}

impl LaneSelector {
    /// Read `raw` as a lane: absent, empty, or `main` is trunk's own lane, and
    /// any other text is a lane name, made one the way a directory's name is.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.filter(|raw| !raw.is_empty()) {
            None | Some(LaneName::TRUNK) => Self::trunk(),
            Some(raw) => Self::named(LaneName::dashed(raw)),
        }
    }

    /// Trunk's own lane.
    pub fn trunk() -> Self {
        Self {
            trunk: true,
            name: None,
        }
    }

    /// A lane name read back from a typed value.
    pub fn named(name: LaneName) -> Self {
        Self {
            trunk: false,
            name: Some(name),
        }
    }

    pub fn is_trunk(&self) -> bool {
        self.trunk
    }

    /// The lane name the text spelled, absent for trunk.
    pub fn name(&self) -> Option<&LaneName> {
        self.name.as_ref()
    }

    /// The lane's name: `main` for trunk, else the name.
    pub fn label(&self) -> &str {
        self.name.as_ref().map_or(LaneName::TRUNK, LaneName::as_str)
    }

    /// Whether two selectors name one lane, a slash name and its dashed form
    /// included.
    pub fn same_lane(&self, other: &Self) -> bool {
        if self.trunk || other.trunk {
            return self.trunk && other.trunk;
        }
        let holds = |lane: &Self, other: &Self| {
            other
                .name
                .as_ref()
                .is_some_and(|name| lane.holds(Some(name), false))
        };
        holds(self, other) || holds(other, self)
    }

    /// Whether a durable record stamped with lane name `recorded` is in the
    /// lane: a trunk selector holds records stamped `main`, any other one
    /// holds records of every name it accepts for a row (the dashed slash
    /// form). A record with no lane is in none.
    pub fn holds_record(&self, recorded: Option<&LaneName>) -> bool {
        let Some(recorded) = recorded else {
            return false;
        };
        if self.trunk {
            return recorded.as_str() == LaneName::TRUNK;
        }
        self.holds(Some(recorded), false)
    }

    /// Whether a row of this lane name and trunk reading is in the lane:
    /// trunk's own lane for trunk, else a lane of the name or its dashed slash
    /// form that is not trunk's.
    fn holds(&self, name: Option<&LaneName>, trunk: bool) -> bool {
        if self.trunk || trunk {
            return self.trunk && trunk;
        }
        let Some(filter) = &self.name else {
            return false;
        };
        let dashed = crate::ids::dashed_name(filter.as_str());
        name.is_some_and(|name| name == filter || name.as_str() == dashed)
    }
}

/// `agent`'s lane name as text.
pub fn lane_label(agent: &AgentState) -> Option<String> {
    Candidate::lane_label(agent)
}

/// Whether `agent` is in the lane `lane` selects.
pub fn agent_in_lane(agent: &AgentState, lane: &LaneSelector) -> bool {
    agent.in_lane(lane)
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TargetErr {
    #[error("{0}")]
    InvalidPaneId(String),
    #[error(
        "agent target `{target}` must start with `@` (try `@{target}`); pane ids like `tmux:%1` are the exception"
    )]
    MissingSigil { target: String },
    #[error("target `{target}` names channel `#{channel}` but channel flag names `{flag}`")]
    ChannelMismatch {
        target: String,
        channel: String,
        flag: String,
    },
    #[error("target `{target}` names channel `#{channel}`, and a channel name holds no `#`")]
    InvalidChannel { target: String, channel: String },
    #[error(
        "no agent matches target `{target}`{suggestion}; run `rimz agents list` to see live agents"
    )]
    NoMatch { target: String, suggestion: String },
    #[error("no agent matches `{target}` in #{channel}{origin_note}\n{elsewhere}")]
    NoMatchInChannel {
        target: String,
        channel: String,
        origin_note: &'static str,
        elsewhere: String,
        correction_channel: Option<String>,
        channel_flag: bool,
    },
    #[error("target `{target}` matches {candidates}")]
    Ambiguous { target: String, candidates: String },
    #[error("pane `{pane_id}` is not bound to a known agent")]
    PaneUnbound { pane_id: PaneId },
    #[error("no team cohort is live {scope}; {fix}")]
    NoTeamCohort {
        target: String,
        scope: String,
        fix: String,
    },
    #[error("`{target}` is ambiguous {scope}: {cohorts}; {fix}")]
    AmbiguousCohort {
        target: String,
        scope: String,
        cohorts: String,
        fix: String,
    },
    #[error(
        "team `{}` ({instance}) {reason}, so `{target}` cannot resolve its leader; {fix}",
        instance.team()
    )]
    TeamLeaderUnavailable {
        target: String,
        instance: Box<TeamInstanceId>,
        reason: String,
        fix: String,
    },
    #[error(
        "{instance} is live, but its leader ({leader}) is not live; message a live member: {hints}"
    )]
    LeaderNotLive {
        target: String,
        instance: Box<TeamInstanceId>,
        leader: String,
        hints: String,
    },
    #[error(
        "`{target}` is ambiguous: {instance}'s leader ({leader}) has {count} live holders; pick one: {candidates}"
    )]
    AmbiguousLeader {
        target: String,
        instance: Box<TeamInstanceId>,
        leader: String,
        count: usize,
        candidates: String,
    },
}

impl TargetErr {
    /// An ambiguity over already resolved, retypeable candidate addresses.
    pub fn ambiguous(target: &str, addresses: &[String]) -> Self {
        Self::Ambiguous {
            target: target.to_owned(),
            candidates: render_candidate_addresses(addresses.iter().cloned()),
        }
    }

    /// Whether this error is a typed refusal from resolving `@leader`.
    pub fn is_leader_refusal(&self) -> bool {
        matches!(
            self,
            Self::NoTeamCohort { .. }
                | Self::AmbiguousCohort { .. }
                | Self::TeamLeaderUnavailable { .. }
                | Self::LeaderNotLive { .. }
                | Self::AmbiguousLeader { .. }
        )
    }
}

/// A parsed agent mention selector — its arity (one or many) is intrinsic.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AgentSelector {
    /// `@all` — every agent in the channel.
    All,
    /// `@leader` — the live leader seat of the team cohort in scope.
    Leader,
    /// `@<kind>` — every agent of that kind in the channel.
    Kind(String),
    /// `@<kind>-<n>` — the nth agent of that kind.
    KindOrdinal(String, u32),
    /// `@<petname>` or a session-id prefix — name beats prefix.
    NameOrSession(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectorTier {
    All,
    Role,
    Kind,
    KindOrdinal,
    ExplicitName,
    Profile,
    Name,
    SessionPrefix,
}

/// A parsed target: a precise pane, or an `@`-mention scoped to a channel.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Pane(PaneId),
    Mention {
        selector: AgentSelector,
        channel: Option<String>,
    },
}

/// The shared accessor surface over the two resolution sources: rollup sessions
/// (`&AgentState`, used by management and parked message records) and the live
/// agent panes the producer bound (`&PaneAgent`, used by `message --steer` and
/// send-now messages). One matcher set serves both; each command chooses the source it
/// resolves over.
trait Candidate<'a>: Copy {
    fn address(self, peers: &[Self]) -> String;
    fn same(self, other: Self) -> bool;
    fn kind(self) -> &'a str;
    fn kind_ordinal(self) -> Option<u32>;
    fn name(self) -> Option<&'a str>;
    fn name_explicit(self) -> bool;
    /// Whether a swap (`restart` or `molt`) replaced this session with a newer
    /// epoch of its launch.
    fn replaced(self) -> bool {
        false
    }
    /// The `[agents.profiles]` profile this agent launched as, when it has one. A
    /// profile is a *type* handle — `@planner` may name several agents — so the
    /// name/profile matcher returns every profile match and lets arity decide.
    fn profile(self) -> Option<&'a str>;
    fn role(self) -> Option<&'a str>;
    fn lane_name(self) -> Option<LaneName>;
    fn in_trunk(self) -> bool;
    fn session_id(self) -> Option<&'a str>;
    fn pane_id(self) -> Option<&'a PaneId>;

    fn role_matches(candidates: Vec<Self>) -> Vec<Self> {
        prefer_claimed(candidates)
    }

    /// The lane name as text.
    fn lane_label(self) -> Option<String> {
        self.lane_name().map(String::from)
    }

    /// The human lane label, else a placeholder.
    fn channel_label(self) -> String {
        self.lane_label()
            .unwrap_or_else(|| "no-worktree".to_owned())
    }

    fn in_lane(self, lane: &LaneSelector) -> bool {
        lane.holds(self.lane_name().as_ref(), self.in_trunk())
    }
}

impl<'a> Candidate<'a> for &'a AgentState {
    fn role_matches(candidates: Vec<Self>) -> Vec<Self> {
        let Some(&first) = candidates.first() else {
            return candidates;
        };
        role_holders(candidates, first.role.as_deref().unwrap_or_default())
    }
    fn address(self, peers: &[Self]) -> String {
        agent_handle(self, peers, true)
    }
    fn same(self, other: Self) -> bool {
        std::ptr::eq(self, other)
    }
    fn kind(self) -> &'a str {
        self.kind.as_str()
    }
    fn kind_ordinal(self) -> Option<u32> {
        self.kind_ordinal
    }
    fn name(self) -> Option<&'a str> {
        self.name.as_deref()
    }
    fn name_explicit(self) -> bool {
        self.name_explicit
    }
    fn replaced(self) -> bool {
        self.replaced
    }
    fn profile(self) -> Option<&'a str> {
        self.profile.as_deref()
    }
    fn role(self) -> Option<&'a str> {
        self.role.as_deref()
    }
    fn lane_name(self) -> Option<LaneName> {
        AgentState::lane_name(self)
    }
    fn in_trunk(self) -> bool {
        AgentState::in_trunk(self)
    }
    fn session_id(self) -> Option<&'a str> {
        (!self.agent_id.is_provisional()).then(|| self.agent_id.as_str())
    }
    fn pane_id(self) -> Option<&'a PaneId> {
        self.pane.as_ref().map(|pane| &pane.pane_id)
    }
}

impl<'a> Candidate<'a> for &'a PaneAgent {
    fn address(self, peers: &[Self]) -> String {
        if self.agent_id.is_none() {
            return self.pane_id.to_string();
        }
        let channel = Candidate::lane_label(self);
        let lane = PaneAgent::lane_name(self);
        let scoped_peers = peers
            .iter()
            .copied()
            .filter(|peer| lane.is_none() || PaneAgent::lane_name(peer) == lane)
            .collect::<Vec<_>>();
        let Some(base) =
            candidate_handle_base(self, &scoped_peers, &scoped_peers, channel.is_some())
        else {
            return self.pane_id.to_string();
        };
        match channel {
            Some(channel) => format!("{base}#{channel}"),
            None => base,
        }
    }
    fn same(self, other: Self) -> bool {
        std::ptr::eq(self, other)
    }
    fn kind(self) -> &'a str {
        self.kind.as_str()
    }
    fn kind_ordinal(self) -> Option<u32> {
        self.kind_ordinal
    }
    fn name(self) -> Option<&'a str> {
        self.name.as_deref()
    }
    fn name_explicit(self) -> bool {
        self.name_explicit
    }
    fn profile(self) -> Option<&'a str> {
        self.profile.as_deref()
    }
    fn role(self) -> Option<&'a str> {
        self.role.as_deref()
    }
    fn lane_name(self) -> Option<LaneName> {
        PaneAgent::lane_name(self)
    }
    fn in_trunk(self) -> bool {
        PaneAgent::in_trunk(self)
    }
    fn session_id(self) -> Option<&'a str> {
        self.agent_id.as_ref().map(|id| id.as_str())
    }
    fn pane_id(self) -> Option<&'a PaneId> {
        Some(&self.pane_id)
    }
}

/// Resolve a target to exactly one rollup agent. `@all` or a kind that fans out
/// to several agents is [`TargetErr::Ambiguous`] here — pick a more specific
/// mention. Used by the single-agent management commands (`show`/`focus`/`wait`/
/// `stop`, `message clear`/`list`).
pub fn resolve_one<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
) -> Result<&'a AgentState, TargetErr> {
    let matches = resolve_many(snapshot, raw, worktree_flag, current_channel)?;
    match matches.as_slice() {
        [one] => Ok(one),
        many => Err(TargetErr::Ambiguous {
            target: raw.to_owned(),
            candidates: render_candidates(many, &addressable_agents(snapshot)),
        }),
    }
}

/// Resolve a target to every matching rollup agent (fan-out). Empty is an error.
/// Used by management fan-out reads and the durable-identity side of parked
/// messages; `message --steer` and send-now messages use [`resolve_targets`].
pub fn resolve_many<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
) -> Result<Vec<&'a AgentState>, TargetErr> {
    Roster::of(snapshot).resolve_many(raw, worktree_flag, current_channel)
}

/// A snapshot's addressable agents and their launch occupants, built once for
/// a caller that resolves or addresses many agents of one snapshot.
struct Roster<'a> {
    snapshot: &'a SidebarSnapshot,
    candidates: Vec<&'a AgentState>,
    launch_candidates: Vec<&'a AgentState>,
    /// `candidates` and `launch_candidates` narrowed to each lane asked so far.
    lanes: std::cell::RefCell<Vec<LaneCandidates<'a>>>,
}

type LaneCandidates<'a> = (
    Option<LaneSelector>,
    Vec<&'a AgentState>,
    Vec<&'a AgentState>,
);

impl<'a> Roster<'a> {
    fn of(snapshot: &'a SidebarSnapshot) -> Self {
        let candidates = addressable_agents(snapshot);
        let launch_candidates = launch_occupants(candidates.iter().copied());
        Self {
            snapshot,
            candidates,
            launch_candidates,
            lanes: std::cell::RefCell::default(),
        }
    }

    fn in_lane(&self, lane: Option<&LaneSelector>) -> (Vec<&'a AgentState>, Vec<&'a AgentState>) {
        let mut lanes = self.lanes.borrow_mut();
        if let Some((_, in_lane, launch_in_lane)) =
            lanes.iter().find(|(known, ..)| known.as_ref() == lane)
        {
            return (in_lane.clone(), launch_in_lane.clone());
        }
        let in_lane = channel_candidates(&self.candidates, lane);
        let launch_in_lane = channel_candidates(&self.launch_candidates, lane);
        lanes.push((lane.cloned(), in_lane.clone(), launch_in_lane.clone()));
        (in_lane, launch_in_lane)
    }

    /// [`resolve_many`] over this roster.
    fn resolve_many(
        &self,
        raw: &str,
        worktree_flag: Option<&str>,
        current_channel: &AddressContext,
    ) -> Result<Vec<&'a AgentState>, TargetErr> {
        resolve_in_lanes(
            raw,
            worktree_flag,
            current_channel,
            &self.candidates,
            &self.launch_candidates,
            |lane| self.in_lane(lane),
        )
    }

    fn first_unique_form(
        &self,
        agent: &AgentState,
        reader: &AddressContext,
        forms: impl IntoIterator<Item = Option<String>>,
    ) -> Option<String> {
        forms.into_iter().flatten().find(|form| {
            self.resolve_many(form, None, reader)
                .is_ok_and(|matches| matches.as_slice() == [agent])
        })
    }

    /// [`paste_address`] over this roster.
    fn paste_address(&self, agent: &AgentState, reader: &AddressContext) -> String {
        let peers = &self.candidates;
        let full = agent_handle(agent, peers, true);
        if !peers.contains(&agent) {
            return agent.session_id().map_or(full, |id| format!("@{id}"));
        }
        self.first_unique_form(
            agent,
            reader,
            [
                Some(handle_base(agent, peers, true)),
                Some(full.clone()),
                agent.session_id().map(|id| format!("@{id}")),
                agent.pane_id().map(ToString::to_string),
            ],
        )
        .unwrap_or(full)
    }

    /// [`instance_address`] over this roster.
    fn instance_address(&self, agent: &AgentState, reader: &AddressContext) -> String {
        let named = agent
            .name
            .as_deref()
            .filter(|name| matches!(classify_selector(name), AgentSelector::NameOrSession(_)))
            .filter(|name| {
                agent.role.as_deref() != Some(*name)
                    && (agent.name_explicit
                        || agent
                            .profile
                            .as_deref()
                            .map(crate::config::display_profile_name)
                            != Some(*name))
            })
            .map(|name| match Candidate::lane_label(agent) {
                Some(lane) => format!("@{name}#{lane}"),
                None => format!("@{name}"),
            });
        let session = agent.session_id().map(|id| format!("@{id}"));
        let fallback = format!("@{}", agent.agent_id);
        if !self.candidates.contains(&agent) {
            return session.or(named).unwrap_or(fallback);
        }
        self.first_unique_form(
            agent,
            reader,
            [
                named.clone(),
                session.clone(),
                agent.pane_id().map(ToString::to_string),
            ],
        )
        .unwrap_or_else(|| named.or(session).unwrap_or(fallback))
    }
}

/// Resolve a target to every matching agent from a caller-supplied durable
/// candidate set. Message dispatch uses this over audit-scope rollups when the
/// live projection missed a receiver.
pub(crate) fn resolve_agents<'a>(
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    candidates: &[&'a AgentState],
) -> Result<Vec<&'a AgentState>, TargetErr> {
    let launch_candidates = launch_occupants(candidates.iter().copied());
    resolve_mentions_with_launch_candidates(
        raw,
        worktree_flag,
        current_channel,
        candidates,
        &launch_candidates,
    )
}

/// Resolve a target to exactly one agent from a caller-supplied durable
/// candidate set.
pub fn resolve_agent<'a>(
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    candidates: &[&'a AgentState],
) -> Result<&'a AgentState, TargetErr> {
    let matches = resolve_agents(raw, worktree_flag, current_channel, candidates)?;
    match matches.as_slice() {
        [one] => Ok(one),
        many => Err(TargetErr::Ambiguous {
            target: raw.to_owned(),
            candidates: render_candidates(many, candidates),
        }),
    }
}

/// Resolve a live message target to every matching live agent pane: bound sessions
/// and lazy (sessionless) panes alike, each addressed by the pane the producer
/// bound this fold — so a daemon-routed session reaches its pane and a just
/// started agent is reachable before its first turn. Empty is an error.
pub fn resolve_targets<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
) -> Result<Vec<&'a PaneAgent>, TargetErr> {
    let candidates: Vec<&PaneAgent> = snapshot.agent_panes.iter().collect();
    resolve_mentions(raw, worktree_flag, current_channel, &candidates)
}

/// One resolved live pane and any lifecycle card it represents.
///
/// `agent` includes a provisional launch card. `exact_agent` is present only
/// after the pane carries a registered lifecycle session and is safe for
/// Waiting, gate, and context decisions.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PaneBinding<'snapshot, 'pane> {
    pub pane: &'pane PaneAgent,
    pub agent: Option<&'snapshot AgentState>,
    pub exact_agent: Option<&'snapshot AgentState>,
}

impl PaneBinding<'_, '_> {
    pub fn matches_agent(&self, agent: &AgentState) -> bool {
        self.agent
            .is_some_and(|bound| bound.card_ref().matches(agent.card_ref()))
    }
}

/// Bind one pane to exact lifecycle state, a same-channel provisional launch,
/// or a sessionless lazy target.
pub(crate) fn pane_binding<'snapshot, 'pane>(
    snapshot: &'snapshot SidebarSnapshot,
    pane: &'pane PaneAgent,
) -> Option<PaneBinding<'snapshot, 'pane>> {
    if let Some(agent_id) = pane.agent_id.as_ref() {
        let agent = find_agent(&snapshot.agents, &pane.kind, agent_id)?;
        return Some(PaneBinding {
            pane,
            agent: Some(agent),
            exact_agent: Some(agent),
        });
    }
    if let Some(agent) = snapshot.agents.iter().find(|agent| {
        !agent.is_provider_subagent()
            && agent.kind == pane.kind
            && agent.agent_id.is_provisional()
            && agent.lane_name() == pane.lane_name()
    }) {
        return Some(PaneBinding {
            pane,
            agent: Some(agent),
            exact_agent: None,
        });
    }
    Some(PaneBinding {
        pane,
        agent: None,
        exact_agent: None,
    })
}

/// Find the live pane associated with one logical card: the pane stamped with the card's own id
/// when there is one, else the first sessionless pane its provisional launch binds.
pub(crate) fn bind_agent<'a>(
    snapshot: &'a SidebarSnapshot,
    agent: &AgentState,
) -> Option<PaneBinding<'a, 'a>> {
    let bindings = || {
        snapshot
            .agent_panes
            .iter()
            .filter_map(|pane| pane_binding(snapshot, pane))
            .filter(|binding| binding.matches_agent(agent))
    };
    bindings()
        .find(|binding| binding.exact_agent.is_some())
        .or_else(|| bindings().next())
}

/// The full agent sessions that can be named in this snapshot. Provider-native
/// subagents remain display-only; pane-backed launched children are peers for
/// messaging and pane operations even though they render under a parent card.
///
/// Every root session that can be named in this snapshot. A pane-bearing
/// snapshot exposes one recipient per pane; shadowed siblings remain audit
/// records resolvable through the audit fallback, never message targets.
///
/// Handle rendering and address resolution read this set; raw root rows are for
/// accounting scans.
pub fn addressable_agents(snapshot: &SidebarSnapshot) -> Vec<&AgentState> {
    snapshot
        .agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent())
        .filter(|agent| !shadowed_by_pane_owner(snapshot, agent))
        .collect()
}

/// The pane-frame form of the one-recipient rule. Co-resident historical roots
/// remain audit records but are not live addresses, including by session id.
pub(crate) fn shadowed_by_pane_owner(snapshot: &SidebarSnapshot, agent: &AgentState) -> bool {
    let Some(stamped_pane) = agent.pane.as_ref().map(|pane| &pane.pane_id) else {
        return false;
    };
    snapshot.agent_panes.iter().any(|pane| {
        &pane.pane_id == stamped_pane
            && pane
                .agent_id
                .as_ref()
                .is_some_and(|owner_id| pane.kind != agent.kind || owner_id != &agent.agent_id)
    })
}

/// The shared mention/pane resolution over any candidate source. `candidates`
/// are the roots in every channel; the channel narrows them for the match while
/// the unfiltered set seeds the channel-aware miss.
fn resolve_mentions<'a, C: Candidate<'a>>(
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    candidates: &[C],
) -> Result<Vec<C>, TargetErr> {
    resolve_mentions_with_launch_candidates(
        raw,
        worktree_flag,
        current_channel,
        candidates,
        candidates,
    )
}

/// The candidates a mention without its own `#channel` selects from: those in
/// `lane`, or every one when the caller stands outside every lane.
fn channel_candidates<'a, C: Candidate<'a>>(
    candidates: &[C],
    lane: Option<&LaneSelector>,
) -> Vec<C> {
    candidates
        .iter()
        .copied()
        .filter(|candidate| lane.is_none_or(|lane| candidate.in_lane(lane)))
        .collect()
}

fn resolve_mentions_with_launch_candidates<'a, C: Candidate<'a>>(
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    candidates: &[C],
    launch_candidates: &[C],
) -> Result<Vec<C>, TargetErr> {
    resolve_in_lanes(
        raw,
        worktree_flag,
        current_channel,
        candidates,
        launch_candidates,
        |lane| {
            (
                channel_candidates(candidates, lane),
                channel_candidates(launch_candidates, lane),
            )
        },
    )
}

/// The resolution itself; `in_lane` gives `candidates` and `launch_candidates`
/// narrowed to a lane, as [`channel_candidates`] narrows them.
fn resolve_in_lanes<'a, C: Candidate<'a>>(
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    candidates: &[C],
    launch_candidates: &[C],
    in_lane: impl FnOnce(Option<&LaneSelector>) -> (Vec<C>, Vec<C>),
) -> Result<Vec<C>, TargetErr> {
    match parse_target(raw)? {
        Target::Pane(pane) => resolve_by_pane(raw, &pane, launch_candidates).map(|one| vec![one]),
        Target::Mention { selector, channel } => {
            let origin = if channel.is_some() || worktree_flag.is_some() {
                ChannelOrigin::Explicit
            } else {
                current_channel.origin
            };
            let channel = reconcile_channel(
                raw,
                channel.as_deref(),
                worktree_flag,
                current_channel.channel.as_ref().map(LaneName::as_str),
            )?;
            let lane = channel
                .as_deref()
                .map(|channel| LaneSelector::parse(Some(channel)));
            // A full session id is a pinned instance address, so it resolves
            // across channels like a pane id. Short prefixes still use the
            // channel-scoped selector path below.
            let exact_session = exact_session_match(&selector, candidates);
            match exact_session.as_slice() {
                [one] => return Ok(vec![*one]),
                [] => {}
                many => {
                    return Err(TargetErr::Ambiguous {
                        target: raw.to_owned(),
                        candidates: render_candidates(many, candidates),
                    });
                }
            }
            let (in_channel, launch_in_channel) = in_lane(lane.as_ref());
            let matches = select_with_launch_candidates(&selector, &in_channel, &launch_in_channel);
            if !matches.is_empty() {
                return Ok(matches);
            }
            Err(no_match_error(
                candidates,
                launch_candidates,
                raw,
                &selector,
                lane.as_ref(),
                origin,
                worktree_flag.is_some(),
            ))
        }
    }
}

/// Choose the winning tier over `candidates`, then match against the tier's
/// pool: `ExplicitName`, `Name`, and `SessionPrefix` read `candidates` (so
/// co-resident non-replaced conversations of one launch keep their names, while
/// [`select_at_tier`] skips `replaced` rows on the two name tiers), and
/// launch-level tiers read `launch_candidates`. `KindOrdinal` retries on
/// `candidates` when `launch_candidates` yields nothing.
fn select_with_launch_candidates<'a, C: Candidate<'a>>(
    selector: &AgentSelector,
    candidates: &[C],
    launch_candidates: &[C],
) -> Vec<C> {
    let Some(tier) = winning_tier(selector, candidates) else {
        return Vec::new();
    };
    let narrowed = match tier {
        SelectorTier::ExplicitName | SelectorTier::Name | SelectorTier::SessionPrefix => candidates,
        SelectorTier::All
        | SelectorTier::Role
        | SelectorTier::Kind
        | SelectorTier::KindOrdinal
        | SelectorTier::Profile => launch_candidates,
    };
    let matches = select_at_tier(tier, selector, narrowed);
    if matches.is_empty() && tier == SelectorTier::KindOrdinal {
        return select_at_tier(tier, selector, candidates);
    }
    matches
}

/// Require the `@` mention sigil (or a pane id). The `message` command calls
/// this so a bare `codex` is a clear miss with the
/// fix, keeping Slack muscle memory. The management commands resolve leniently
/// so a run id or bare pet name still works.
pub fn require_mention(raw: &str) -> Result<(), TargetErr> {
    if raw.contains(':') || raw.starts_with('@') {
        return Ok(());
    }
    Err(TargetErr::MissingSigil {
        target: raw.to_owned(),
    })
}

/// Whether `raw` is the `@leader` handle (`@leader`, `leader`, or
/// `@leader#<lane>`). A pane id is never `@leader`.
pub fn is_leader(raw: &str) -> bool {
    matches!(
        parse_target(raw),
        Ok(Target::Mention {
            selector: AgentSelector::Leader,
            ..
        })
    )
}

/// Shell-quoted `rimz message` hint targeting one concrete member handle.
/// Passes `--` before prompts starting with `-` so clap does not read them as
/// flags; omits the prompt argument in favor of `'<text>'` when `prompt` is
/// `None`.
pub(crate) fn message_member_hint(handle: &str, prompt: Option<&str>) -> String {
    let mut args = vec!["rimz", "message", handle];
    match prompt {
        Some(prompt) => {
            if prompt.starts_with('-') {
                args.push("--");
            }
            args.push(prompt);
        }
        None => args.push("<text>"),
    }
    // Handles and prompts carry no NUL byte, the only input shlex refuses.
    shlex::try_join(args).expect("message hint words carry no NUL byte")
}

/// Concrete retypeable addresses for `cohorts`: `@leader#<lane>` when
/// `allow_unique_lane` is true and a cohort is alone in its lane, otherwise
/// each live member's handle. The boolean reports whether every cohort yielded
/// a `@leader#<lane>` address.
fn cohort_target_choices(
    cohorts: &[TeamCohort<'_>],
    peers: &[&AgentState],
    allow_unique_lane: bool,
) -> (Vec<String>, bool) {
    let mut choices = Vec::new();
    let mut all_leader_lanes = allow_unique_lane && !cohorts.is_empty();
    for cohort in cohorts {
        if allow_unique_lane && let Some(address) = cohort.unique_leader_address(cohorts) {
            choices.push(address);
            continue;
        }
        all_leader_lanes = false;
        choices.extend(
            cohort
                .members
                .iter()
                .map(|member| agent_handle(member, peers, true)),
        );
    }
    (choices, all_leader_lanes)
}

/// Resolve `@leader` (or `@leader#<lane>`) to the one live leader seat of the
/// team cohort in scope. Team leader seat rules are supplied by
/// `load_leader_seat` so `address` reads no configuration itself.
pub fn resolve_leader<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    mut load_leader_seat: impl FnMut(
        &str,
    )
        -> Result<Option<crate::config::effective::TeamLeaderSeat>, String>,
) -> Result<&'a AgentState, TargetErr> {
    let Target::Mention {
        selector: AgentSelector::Leader,
        channel,
    } = parse_target(raw)?
    else {
        return Err(TargetErr::NoMatch {
            target: raw.to_owned(),
            suggestion: String::new(),
        });
    };
    let channel = reconcile_channel(
        raw,
        channel.as_deref(),
        worktree_flag,
        current_channel.channel.as_ref().map(LaneName::as_str),
    )?;
    let lane = channel
        .as_deref()
        .map(|channel| LaneSelector::parse(Some(channel)));
    let peers = addressable_agents(snapshot);
    let all_cohorts = team_cohorts(peers.iter().copied());
    let cohorts = match lane.as_ref() {
        Some(lane) => team_cohorts(channel_candidates(&peers, Some(lane))),
        None => all_cohorts.clone(),
    };
    if cohorts.is_empty() {
        let scope = lane.as_ref().map_or_else(
            || "in this room".to_owned(),
            |l| format!("in #{}", l.label()),
        );
        let fix = if lane.is_some() && !all_cohorts.is_empty() {
            let (elsewhere, _) = cohort_target_choices(&all_cohorts, &peers, true);
            format!("live cohorts elsewhere: {}", elsewhere.join(", "))
        } else {
            let target_lane = lane.as_ref().map_or("<lane>", LaneSelector::label);
            format!(
                "start one with `rimz teams <team>#{target_lane}` or list teams with `rimz teams list`"
            )
        };
        return Err(TargetErr::NoTeamCohort {
            target: raw.to_owned(),
            scope,
            fix,
        });
    }
    if cohorts.len() > 1 {
        let scope = lane.as_ref().map_or_else(
            || "in this room".to_owned(),
            |l| format!("in #{}", l.label()),
        );
        let cohort_list = cohorts
            .iter()
            .map(|cohort| cohort.instance.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let (choices, all_leader_lanes) = cohort_target_choices(&cohorts, &peers, lane.is_none());
        let fix = if all_leader_lanes {
            format!("specify a lane: {}", choices.join(", "))
        } else {
            format!("name a member directly: {}", choices.join(", "))
        };
        return Err(TargetErr::AmbiguousCohort {
            target: raw.to_owned(),
            scope,
            cohorts: cohort_list,
            fix,
        });
    }
    let cohort = &cohorts[0];
    let live_members = || {
        cohort
            .members
            .iter()
            .map(|member| agent_handle(member, &peers, true))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let seat = match load_leader_seat(cohort.team()) {
        Ok(Some(seat)) => seat,
        Ok(None) => {
            return Err(TargetErr::TeamLeaderUnavailable {
                target: raw.to_owned(),
                instance: Box::new(cohort.instance.clone()),
                reason: "is no longer configured".to_owned(),
                fix: format!("name a live member directly: {}", live_members()),
            });
        }
        Err(detail) => {
            return Err(TargetErr::TeamLeaderUnavailable {
                target: raw.to_owned(),
                instance: Box::new(cohort.instance.clone()),
                reason: format!("failed to load ({detail})"),
                fix: format!("name a live member directly: {}", live_members()),
            });
        }
    };
    let leader_label = match &seat {
        crate::config::effective::TeamLeaderSeat::Role(role) => role.as_str(),
        crate::config::effective::TeamLeaderSeat::Ordinal { label, .. } => label.as_str(),
    };
    let holders = leader_holders(&cohort.members, &seat);
    match holders.as_slice() {
        [one] => Ok(*one),
        [] => {
            let hints = cohort
                .members
                .iter()
                .map(|member| message_member_hint(&agent_handle(member, &peers, true), None))
                .collect::<Vec<_>>()
                .join("; ");
            Err(TargetErr::LeaderNotLive {
                target: raw.to_owned(),
                instance: Box::new(cohort.instance.clone()),
                leader: leader_label.to_owned(),
                hints,
            })
        }
        many => Err(TargetErr::AmbiguousLeader {
            target: raw.to_owned(),
            instance: Box::new(cohort.instance.clone()),
            leader: leader_label.to_owned(),
            count: many.len(),
            candidates: many
                .iter()
                .map(|member| agent_handle(member, &peers, true))
                .collect::<Vec<_>>()
                .join(", "),
        }),
    }
}

/// Live members of a cohort that hold `seat` (the declared role on a roled
/// team, or the written leader cell's launch ordinal on a roleless team), with
/// molt replacement and claimed-wins applied uniformly.
fn leader_holders<'a>(
    members: &[&'a AgentState],
    seat: &crate::config::effective::TeamLeaderSeat,
) -> Vec<&'a AgentState> {
    prefer_claimed(
        members
            .iter()
            .copied()
            .filter(|member| seat.matches_member(member.role.as_deref(), member.launch_ordinal))
            .filter(|member| !member.replaced)
            .collect(),
    )
}

/// Whether `raw` is the broadcast handle `@all` — the explicit "everyone in the
/// channel" address. A broadcast opts into fan-out on its own, so it needs no
/// `--all`; a pane id is never a broadcast.
pub(crate) fn is_broadcast(raw: &str) -> bool {
    !raw.contains(':') && selector_of(raw) == "all"
}

/// Prefix a group send with the addressed selector so receivers read it as a
/// group message, not a private one. The marker drops any `#channel` suffix.
pub(crate) fn group_prefixed(raw: &str, text: &str) -> String {
    format!("@{}, {text}", selector_of(raw))
}

/// The selector and resolved channel a `--create` launch needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateMention {
    /// The bare handle (`codex`, `planner`, `swift-otter`, `claude-2`). The
    /// caller decides whether it names a launchable *type* (a kind or an profile)
    /// or a specific instance that must already exist.
    pub selector: String,
    /// The channel to launch into: an inline `#name`, the `--worktree` flag, or
    /// the current channel. `None` only outside any channel.
    pub channel: Option<String>,
}

/// Resolve `raw` into the selector and channel a `--create` launch would use, or
/// `None` when the target cannot create a fresh agent: a precise pane address,
/// the `@all` broadcast, or `@leader`. An inline `#channel`/`--worktree`
/// mismatch still errors, so create-on-miss reuses the same channel
/// reconciliation as delivery.
pub fn create_mention(
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: Option<&str>,
) -> Result<Option<CreateMention>, TargetErr> {
    match parse_target(raw)? {
        Target::Pane(_)
        | Target::Mention {
            selector: AgentSelector::All | AgentSelector::Leader,
            ..
        } => Ok(None),
        Target::Mention { channel, .. } => {
            let channel =
                reconcile_channel(raw, channel.as_deref(), worktree_flag, current_channel)?;
            Ok(Some(CreateMention {
                selector: selector_of(raw).to_owned(),
                channel,
            }))
        }
    }
}

/// Parse the target grammar into the bare selector and any inline `#channel`.
/// Callers that keep their own match policy use this without opting into the
/// resolver's candidate selection.
pub fn parse_selector(raw: &str) -> Result<(String, Option<String>), TargetErr> {
    match parse_target(raw)? {
        Target::Pane(_) => Ok((raw.to_owned(), None)),
        Target::Mention { selector, channel } => Ok((selector_text(&selector), channel)),
    }
}

/// Reconcile an inline target channel with the caller's channel flag and
/// fallback channel. This exposes the resolver's channel grammar without its
/// candidate selection tiers.
pub fn reconcile_channel(
    raw: &str,
    inline: Option<&str>,
    flag: Option<&str>,
    current: Option<&str>,
) -> Result<Option<String>, TargetErr> {
    if let Some(channel) = inline.filter(|channel| channel.contains('#')) {
        return Err(TargetErr::InvalidChannel {
            target: raw.to_owned(),
            channel: channel.to_owned(),
        });
    }
    let same_lane = |channel: &str, flag: &str| {
        LaneSelector::parse(Some(channel)).same_lane(&LaneSelector::parse(Some(flag)))
    };
    let reconciled = match (inline, flag) {
        (Some(channel), Some(flag)) if !same_lane(channel, flag) => {
            return Err(TargetErr::ChannelMismatch {
                target: raw.to_owned(),
                channel: channel.to_owned(),
                flag: flag.to_owned(),
            });
        }
        (Some(channel), _) => Some(channel.to_owned()),
        (None, Some(flag)) => Some(flag.to_owned()),
        (None, None) => None,
    };
    Ok(reconciled.or_else(|| current.map(ToOwned::to_owned)))
}

fn parse_target(raw: &str) -> Result<Target, TargetErr> {
    if raw.contains(':') {
        let pane = PaneId::parse(raw).map_err(|err| TargetErr::InvalidPaneId(err.to_string()))?;
        return Ok(Target::Pane(pane));
    }
    let (agent_part, channel) = match raw.split_once('#') {
        Some((agent, chan)) if !chan.is_empty() => (agent, Some(chan.to_owned())),
        _ => (raw, None),
    };
    // The `@` sigil is optional at the resolver — strip it when present. Strict
    // `@`-or-error lives in `require_mention`, applied only by message.
    let selector = agent_part.strip_prefix('@').unwrap_or(agent_part);
    if selector.is_empty() {
        return Err(TargetErr::NoMatch {
            target: raw.to_owned(),
            suggestion: String::new(),
        });
    }
    Ok(Target::Mention {
        selector: classify_selector(selector),
        channel,
    })
}

fn selector_text(selector: &AgentSelector) -> String {
    match selector {
        AgentSelector::All => "all".to_owned(),
        AgentSelector::Leader => "leader".to_owned(),
        AgentSelector::Kind(kind) | AgentSelector::NameOrSession(kind) => kind.clone(),
        AgentSelector::KindOrdinal(kind, ordinal) => format!("{kind}-{ordinal}"),
    }
}

fn classify_selector(selector: &str) -> AgentSelector {
    if selector == "all" {
        return AgentSelector::All;
    }
    if selector == "leader" {
        return AgentSelector::Leader;
    }
    if let Some((kind, ordinal)) = parse_ordinal_selector(selector) {
        return AgentSelector::KindOrdinal(kind.to_owned(), ordinal);
    }
    if crate::agents::known_kinds().any(|kind| kind == selector) {
        return AgentSelector::Kind(selector.to_owned());
    }
    AgentSelector::NameOrSession(selector.to_owned())
}

fn select<'a, C: Candidate<'a>>(selector: &AgentSelector, candidates: &[C]) -> Vec<C> {
    let Some(tier) = winning_tier(selector, candidates) else {
        return Vec::new();
    };
    select_at_tier(tier, selector, candidates)
}

/// Select candidates matching `tier`. `ExplicitName` and `Name` skip rows
/// marked `replaced` (from a `restart` or `molt` swap) so `@name` resolves to
/// the launch holder in both [`select_with_launch_candidates`] and handle
/// rendering ([`select`]), while co-resident non-replaced conversations of one
/// launch keep their names and `SessionPrefix` keeps reading every row.
fn select_at_tier<'a, C: Candidate<'a>>(
    tier: SelectorTier,
    selector: &AgentSelector,
    candidates: &[C],
) -> Vec<C> {
    let mut matches = candidates
        .iter()
        .copied()
        .filter(|candidate| tier_matches(tier, selector, *candidate))
        .collect::<Vec<_>>();
    if matches!(tier, SelectorTier::ExplicitName | SelectorTier::Name) {
        matches.retain(|candidate| !candidate.replaced());
    }
    if tier == SelectorTier::Role {
        matches = C::role_matches(matches);
    }
    if let (SelectorTier::SessionPrefix, AgentSelector::NameOrSession(selector)) = (tier, selector)
    {
        matches = prefer_exact_session(selector, matches);
    }
    matches
}

/// Returns `None` for [`AgentSelector::Leader`], which resolves only through
/// [`resolve_leader`] and never matches stored agents directly.
fn winning_tier<'a, C: Candidate<'a>>(
    selector: &AgentSelector,
    candidates: &[C],
) -> Option<SelectorTier> {
    match selector {
        AgentSelector::All => Some(SelectorTier::All),
        AgentSelector::Leader => None,
        AgentSelector::Kind(kind) => Some(
            if candidates
                .iter()
                .copied()
                .any(|candidate| candidate.role() == Some(kind.as_str()))
            {
                SelectorTier::Role
            } else {
                SelectorTier::Kind
            },
        ),
        AgentSelector::KindOrdinal(..) => Some(SelectorTier::KindOrdinal),
        AgentSelector::NameOrSession(_) => Some(
            [
                SelectorTier::Role,
                SelectorTier::ExplicitName,
                SelectorTier::Profile,
                SelectorTier::Name,
                SelectorTier::SessionPrefix,
            ]
            .into_iter()
            .find(|tier| {
                candidates
                    .iter()
                    .copied()
                    .any(|candidate| tier_matches(*tier, selector, candidate))
            })
            .unwrap_or(SelectorTier::SessionPrefix),
        ),
    }
}

fn tier_matches<'a, C: Candidate<'a>>(
    tier: SelectorTier,
    selector: &AgentSelector,
    candidate: C,
) -> bool {
    match (tier, selector) {
        (SelectorTier::All, AgentSelector::All) => true,
        (SelectorTier::Role, AgentSelector::Kind(value))
        | (SelectorTier::Role, AgentSelector::NameOrSession(value)) => {
            candidate.role() == Some(value.as_str())
        }
        (SelectorTier::Kind, AgentSelector::Kind(value)) => candidate.kind() == value,
        (SelectorTier::KindOrdinal, AgentSelector::KindOrdinal(kind, ordinal)) => {
            candidate.kind() == kind && candidate.kind_ordinal() == Some(*ordinal)
        }
        (SelectorTier::ExplicitName, AgentSelector::NameOrSession(value)) => {
            candidate.name_explicit() && candidate.name() == Some(value.as_str())
        }
        (SelectorTier::Profile, AgentSelector::NameOrSession(value)) => {
            candidate.profile().is_some_and(|profile| {
                profile == value || crate::config::display_profile_name(profile) == value
            })
        }
        (SelectorTier::Name, AgentSelector::NameOrSession(value)) => {
            candidate.name() == Some(value.as_str())
        }
        (SelectorTier::SessionPrefix, AgentSelector::NameOrSession(value)) => candidate
            .session_id()
            .is_some_and(|id| id.starts_with(value.as_str())),
        _ => false,
    }
}

fn exact_session_match<'a, C: Candidate<'a>>(selector: &AgentSelector, candidates: &[C]) -> Vec<C> {
    let AgentSelector::NameOrSession(selector) = selector else {
        return Vec::new();
    };
    candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.session_id() == Some(selector.as_str()))
        .collect()
}

fn resolve_by_pane<'a, C: Candidate<'a>>(
    raw: &str,
    pane_id: &PaneId,
    candidates: &[C],
) -> Result<C, TargetErr> {
    let matches: Vec<C> = candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.pane_id() == Some(pane_id))
        .collect();
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => Err(TargetErr::PaneUnbound {
            pane_id: pane_id.clone(),
        }),
        many => Err(TargetErr::Ambiguous {
            target: raw.to_owned(),
            candidates: render_candidates(many, candidates),
        }),
    }
}

fn parse_ordinal_selector(selector: &str) -> Option<(&str, u32)> {
    let (kind, raw_ordinal) = selector.rsplit_once('-')?;
    if !crate::agents::known_kinds().any(|known| known == kind) {
        return None;
    }
    let ordinal = raw_ordinal.parse::<u32>().ok()?;
    (ordinal > 0).then_some((kind, ordinal))
}

/// Whether something holds this launch: a registered session, a bound pane, or
/// both. A card with neither is one nobody ever claimed, because the launch died
/// before it bound.
fn is_claimed<'a, C: Candidate<'a>>(candidate: C) -> bool {
    candidate.session_id().is_some() || candidate.pane_id().is_some()
}

/// Drop a role's unclaimed matches in the lanes where a claimed match answers
/// for the role, so a role handle survives a launch card left behind in its own
/// lane. A role is singular within a lane and nowhere wider, so the yield never
/// crosses one: with no channel in scope, a claimed holder in one lane leaves an
/// unclaimed card in another standing, and the send refuses as ambiguous rather
/// than delivering silently to the wrong lane. An unclaimed card with no claimed
/// lane-mate likewise stands, keeping a lone starting card addressable through
/// the park-then-fold path. Inert on the live-pane source, where every candidate
/// carries a pane.
fn prefer_claimed<'a, C: Candidate<'a>>(candidates: Vec<C>) -> Vec<C> {
    let claimed_lanes: Vec<String> = candidates
        .iter()
        .copied()
        .filter(|candidate| is_claimed(*candidate))
        .map(|candidate| candidate.channel_label())
        .collect();
    candidates
        .into_iter()
        .filter(|candidate| {
            is_claimed(*candidate) || !claimed_lanes.contains(&candidate.channel_label())
        })
        .collect()
}

/// The current holders of `role`: standing molt successors replace their
/// predecessors before the claimed-wins rule. The Role tier delegates here,
/// so harness lookups and `@role` addresses agree.
pub fn role_holders<'a>(
    members: impl IntoIterator<Item = &'a AgentState>,
    role: &str,
) -> Vec<&'a AgentState> {
    prefer_claimed(
        members
            .into_iter()
            .filter(|member| member.role.as_deref() == Some(role))
            .filter(|member| !member.replaced)
            .collect(),
    )
}

fn prefer_exact_session<'a, C: Candidate<'a>>(selector: &str, candidates: Vec<C>) -> Vec<C> {
    let exact: Vec<C> = candidates
        .iter()
        .copied()
        .filter(|candidate| candidate.session_id() == Some(selector))
        .collect();
    if exact.is_empty() { candidates } else { exact }
}

/// Build the right miss for a mention that matched nothing. When a channel was
/// in play and the selector matches *elsewhere*, name those channels so the
/// fix is obvious; otherwise fall back to the generic did-you-mean miss.
fn no_match_error<'a, C: Candidate<'a>>(
    everywhere: &[C],
    launch_candidates: &[C],
    raw: &str,
    selector: &AgentSelector,
    lane: Option<&LaneSelector>,
    origin: ChannelOrigin,
    channel_flag: bool,
) -> TargetErr {
    if let Some(lane) = lane {
        let elsewhere = select_with_launch_candidates(selector, everywhere, launch_candidates);
        if !elsewhere.is_empty() {
            let correction_channel = elsewhere.iter().find_map(|candidate| {
                candidate.lane_name()?;
                let lane = candidate.channel_label();
                let address = format!("@{}#{lane}", selector_of(raw));
                (parse_target(&address).is_ok() && shlex::try_quote(&address).is_ok())
                    .then_some(lane)
            });
            let mut elsewhere = format!("@{} is in {}", selector_of(raw), channel_list(&elsewhere));
            if let Some(lane) = &correction_channel {
                if channel_flag {
                    let target = format!("@{}", selector_of(raw));
                    if let (Ok(target), Ok(lane)) =
                        (shlex::try_quote(&target), shlex::try_quote(lane))
                    {
                        elsewhere.push_str(&format!(
                            ": use {target} with --channel {lane} or --worktree {lane}"
                        ));
                    }
                } else if let Ok(address) =
                    shlex::try_quote(&format!("@{}#{lane}", selector_of(raw)))
                {
                    elsewhere.push_str(&format!(": {address}"));
                }
            }
            return TargetErr::NoMatchInChannel {
                target: raw.to_owned(),
                channel: match origin {
                    ChannelOrigin::Explicit | ChannelOrigin::Root => lane.label().to_owned(),
                    ChannelOrigin::Directory | ChannelOrigin::Stamped => {
                        lane.name().map_or("main", LaneName::as_str).to_owned()
                    }
                },
                origin_note: match origin {
                    ChannelOrigin::Directory => " (taken from a directory's name)",
                    ChannelOrigin::Root | ChannelOrigin::Stamped | ChannelOrigin::Explicit => "",
                },
                elsewhere,
                correction_channel,
                channel_flag,
            };
        }
    }
    TargetErr::NoMatch {
        target: raw.to_owned(),
        suggestion: suggest_names(raw, everywhere),
    }
}

/// One live launch of a configured team in a lane.
#[derive(Clone, Debug)]
pub struct TeamCohort<'a> {
    pub instance: TeamInstanceId,
    pub members: Vec<&'a AgentState>,
}

impl<'a> TeamCohort<'a> {
    /// The member `rimz teams focus` takes you to: the actionable member with the highest
    /// attention score (the earlier one on a tie), else the member in the `leader` role, else
    /// the first member. `attention_scores` is keyed by session id; a member it lacks scores
    /// zero.
    pub fn focus_member(
        &self,
        leader: Option<&str>,
        attention_scores: &HashMap<&str, u32>,
        now: jiff::Timestamp,
    ) -> &'a AgentState {
        let score = |agent: &AgentState| {
            attention_scores
                .get(agent.agent_id.as_str())
                .copied()
                .unwrap_or_default()
        };
        let actionable = self
            .members
            .iter()
            .copied()
            .filter(|agent| agent.effective_status(now).is_actionable())
            .fold(None, |best, candidate| match best {
                Some(best) if score(best) >= score(candidate) => Some(best),
                _ => Some(candidate),
            });
        actionable
            .or_else(|| {
                leader.and_then(|leader| {
                    self.members
                        .iter()
                        .copied()
                        .find(|agent| agent.role.as_deref() == Some(leader))
                })
            })
            // `team_cohorts` only creates cohorts after inserting a live member.
            .unwrap_or_else(|| {
                self.members
                    .first()
                    .copied()
                    .expect("team_cohorts emits non-empty cohorts")
            })
    }
}

impl TeamCohort<'_> {
    pub fn team(&self) -> &str {
        self.instance.team()
    }

    /// The cohort's lane as `team#<lane>` spells it: its name, or `external`.
    pub fn channel(&self) -> &str {
        self.instance.lane_text()
    }

    /// `@leader#<lane>` when this cohort has a lane that no other cohort in
    /// `cohorts` shares.
    pub fn unique_leader_address(&self, cohorts: &[Self]) -> Option<String> {
        let lane = self.instance.lane()?;
        (cohorts
            .iter()
            .filter(|other| other.instance.lane() == Some(lane))
            .count()
            == 1)
            .then(|| format!("@leader#{lane}"))
    }

    /// Whether `agent`'s exact provider and session identity is a member.
    pub fn contains(&self, agent: &AgentState) -> bool {
        self.members
            .iter()
            .any(|member| member.kind == agent.kind && member.agent_id == agent.agent_id)
    }

    /// Whether every member works in `worktree`, a lexically normalized path.
    pub fn in_worktree(&self, worktree: &std::path::Path) -> bool {
        self.members.iter().all(|member| {
            member.worktree_path.as_deref().is_some_and(|path| {
                crate::utils::path::normalize_path_lexical(std::path::Path::new(path)) == worktree
            })
        })
    }

    /// The checkout the cohort's board lives in: the one worktree all its members work in.
    pub fn board_checkout(&self) -> Option<std::path::PathBuf> {
        self.members
            .first()
            .and_then(|agent| agent.worktree_path.as_deref())
            .map(std::path::PathBuf::from)
            .filter(|path| self.in_worktree(&crate::utils::path::normalize_path_lexical(path)))
    }
}

/// Group conversation rows by shared launch id and agent-process/pane
/// incarnation. Relaunches that reuse a launch id remain separate groups, and
/// unstamped rows form singleton groups.
fn launch_groups<'a>(agents: impl IntoIterator<Item = &'a AgentState>) -> Vec<Vec<&'a AgentState>> {
    let mut groups: Vec<Vec<&AgentState>> = Vec::new();
    // The groups each launch id opened, in opening order, so a row is
    // compared only with the groups of its own launch id.
    let mut by_launch: HashMap<&AgentSessionId, Vec<usize>> = HashMap::new();
    for agent in agents
        .into_iter()
        .filter(|agent| !agent.is_provider_subagent())
    {
        let Some(launch_id) = agent.launch_id.as_ref() else {
            groups.push(vec![agent]);
            continue;
        };
        let opened = by_launch.entry(launch_id).or_default();
        let joined = opened.iter().copied().find(|&index| {
            groups[index]
                .iter()
                .all(|member| crate::store::session_death::same_agent_instance(member, agent))
        });
        match joined {
            Some(index) => groups[index].push(agent),
            None => {
                opened.push(groups.len());
                groups.push(vec![agent]);
            }
        }
    }
    groups
}

/// Select one row to represent a launch group. A live row wins by pane-owner
/// order; an entirely ended group keeps its latest activity as the resume
/// representative.
fn launch_occupant<'a>(group: &[&'a AgentState]) -> Option<&'a AgentState> {
    group
        .iter()
        .copied()
        .filter(|agent| agent.ended_at.is_none())
        .min_by(|left, right| left.compare_same_pane_owner(right))
        .or_else(|| {
            group.iter().copied().max_by(|left, right| {
                left.last_activity
                    .cmp(&right.last_activity)
                    .then_with(|| left.agent_id.cmp(&right.agent_id))
            })
        })
}

// `harness::fleet::LaunchRows` mirrors this membership rule as hash keys; a
// change to `agents::state::launch_members` changes that index too.
fn launch_members<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    kind: &AgentKind,
    id: &AgentSessionId,
) -> Vec<&'a AgentState> {
    crate::agents::state::launch_members(agents, kind, id)
}

/// Members of the requested launches, each once even for overlapping aliases.
/// [`launch_row`] over these rows selects as it does over the whole snapshot;
/// it reads context only on live members, which the caller attaches.
pub fn launch_rows<'a, 'key>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    keys: impl IntoIterator<Item = (&'key AgentKind, &'key AgentSessionId)>,
) -> Vec<&'a AgentState> {
    let mut rows = BTreeMap::new();
    for (kind, id) in keys {
        for member in launch_members(agents.clone(), kind, id) {
            rows.entry((&member.kind, &member.agent_id))
                .or_insert(member);
        }
    }
    rows.into_values().collect()
}

/// Current row of a launch, including a legacy session-id alias.
///
/// Accepts a reusable borrowed row view, including a layered rollup. Only
/// the launch's holder rows ([`crate::agents::state::launch_holder`]) are
/// candidates, so a session a swap replaced is never the current row.
///
/// - Live rows win by pane-owner order.
/// - A live row that holds `id` now beats a live row that held it before a
///   revive, so a successor still running on the id keeps its own launch.
/// - An ended launch keeps its latest-active row.
/// - Attach rest certificates before selecting among live rows.
/// - One launch can be live in several panes (an exact-id resume of a
///   cleared conversation); a caller that needs the row on a given pane
///   filters by pane first.
/// - A lookup by an earlier launch id (`prior_launch_ids`) returns the row
///   that resumed it, so a caller acting on that row for a record stamped with
///   the earlier launch first checks the record's own match on it
///   (`RunRecord::matches_agent`).
pub fn launch_row<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    kind: &AgentKind,
    id: &AgentSessionId,
) -> Option<&'a AgentState> {
    let members = crate::agents::state::launch_holder(&launch_members(agents, kind, id));
    let live_holders: Vec<_> = members
        .iter()
        .copied()
        .filter(|agent| {
            agent.ended_at.is_none()
                && (&agent.agent_id == id
                    || agent.launch_id.as_ref() == Some(id)
                    || !agent.prior_launch_ids.contains(id))
        })
        .collect();
    launch_occupant(if live_holders.is_empty() {
        &members
    } else {
        &live_holders
    })
}

/// Whether `agent` is its launch's current row, as [`launch_row`] selects it.
///
/// An ended predecessor conversation shares its live successor's launch id,
/// launcher, and open peer run, so a per-launch judgement (liveness, a turn to
/// settle) filters through here rather than reading each row on its own.
pub fn is_launch_row<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    agent: &AgentState,
) -> bool {
    launch_row(
        agents,
        &agent.kind,
        agent.launch_id.as_ref().unwrap_or(&agent.agent_id),
    )
    .is_some_and(|row| std::ptr::eq(row, agent))
}

/// One representative per launch instance. Every conversation in an agent
/// instance shares its `launch_id`; this selector alone decides which row the
/// launch currently is. It reads `holds_open_turn`, so callers that need the
/// current answer must attach rest certificates first. A session its agent's
/// holder replaced (an earlier session in another pane, a swap that failed
/// before binding) is no representative.
pub(crate) fn launch_occupants<'a>(
    agents: impl IntoIterator<Item = &'a AgentState>,
) -> Vec<&'a AgentState> {
    let agents: Vec<&AgentState> = agents.into_iter().collect();
    let holders = crate::agents::state::LaunchHolders::new(agents.iter().copied());
    launch_groups(agents.into_iter().filter(|agent| !holders.replaced(agent)))
        .into_iter()
        .filter_map(|group| launch_occupant(&group))
        .collect()
}

/// Group live root team members by team and lane.
///
/// Agents launched outside a named lane share the `external` fallback, matching
/// the teams catalogue.
pub fn team_cohorts<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
) -> Vec<TeamCohort<'a>> {
    let mut grouped: BTreeMap<TeamInstanceId, Vec<&AgentState>> = BTreeMap::new();
    for agent in launch_occupants(agents)
        .into_iter()
        .filter(|agent| agent.ended_at.is_none())
    {
        let Some(instance) = agent.team_instance() else {
            continue;
        };
        grouped.entry(instance).or_default().push(agent);
    }
    grouped
        .into_iter()
        .map(|(instance, members)| TeamCohort { instance, members })
        .collect()
}

/// The `rimz subagents` children of `parent` (never a peer or team it launched, which
/// `AgentState::launcher_is` names).
///
/// Ended children remain in this projection so callers can list and wait on
/// completed supervised work. Lifecycle commands filter to live rows.
pub fn launched_children<'a>(agents: &'a [AgentState], parent: &AgentState) -> Vec<&'a AgentState> {
    let members = launch_members(
        agents,
        &parent.kind,
        parent.launch_id.as_ref().unwrap_or(&parent.agent_id),
    );
    by_registration(
        agents
            .iter()
            .filter(|child| {
                is_launched_child_of(child, parent)
                    || members
                        .iter()
                        .any(|member| is_launched_child_of(child, member))
            })
            .collect(),
    )
}

/// Everything `launcher` launched that can sit in its fleet: its launched
/// children plus the top-level peers stamped with it as their launcher.
///
/// This is the lineage selector only; whether a member's run reports back is
/// decided by `ReportTo` in `harness::fleet`. Peers keep their own lifecycle,
/// so stop, nesting, orphan reaping, and attribution use
/// [`launched_children`].
///
/// Returns every conversation row of a launch, ended predecessors included;
/// judge a launch's liveness through [`is_launch_row`], never per row. Team
/// seats are left out: a reporting team reports once at Done, not through this
/// fleet.
pub fn launched_fleet<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    launcher: &AgentState,
) -> Vec<&'a AgentState> {
    let members = launch_members(
        agents.clone(),
        &launcher.kind,
        launcher.launch_id.as_ref().unwrap_or(&launcher.agent_id),
    );
    by_registration(
        agents
            .into_iter()
            .filter(|agent| !agent.is_team_seat())
            .filter(|agent| {
                agent.launcher_is(launcher)
                    || members.iter().any(|member| agent.launcher_is(member))
            })
            .collect(),
    )
}

/// The current row of the launch that parents `child`.
pub fn launched_parent<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    child: &AgentState,
) -> Option<&'a AgentState> {
    if !child.is_launched_child() {
        return None;
    }
    launch_row(
        agents,
        child.parent_agent_kind.as_ref().unwrap_or(&child.kind),
        child.parent_agent_id.as_ref()?,
    )
}

fn is_launched_child_of(child: &AgentState, parent: &AgentState) -> bool {
    child.is_launched_child() && child.parent_is(parent)
}

fn by_registration(mut children: Vec<&AgentState>) -> Vec<&AgentState> {
    children.sort_by_key(|agent| (agent.registered_at, agent.agent_id.clone()));
    children
}

/// The team whose members occupy this lane, from the durable rollup.
///
/// A team launch takes an explicit channel name, a worktree's own lane, or the
/// team's own name in place at trunk, so the channel string need not name the
/// team. The stamped `team` on the lane's agents does. `None` when
/// the lane holds no team members, or holds members of more than one team.
pub fn channel_team<'a>(agents: &'a [AgentState], channel: &LaneName) -> Option<&'a str> {
    let mut found: Option<&str> = None;
    for agent in agents {
        let Some(team) = agent.team.as_deref().filter(|team| !team.is_empty()) else {
            continue;
        };
        if agent.lane_name().as_ref() != Some(channel) {
            continue;
        }
        match found {
            None => found = Some(team),
            Some(existing) if existing == team => {}
            Some(_) => return None,
        }
    }
    found
}

/// The lane a message is delivered into: the bound session's channel when known,
/// else the live pane's channel, else the lane the address resolved within.
///
/// A freshly launched pane may not have captured its channel yet; the addressed
/// scope keeps same-channel hand-offs from rendering a spurious `#channel` on
/// the structured message header.
pub(crate) fn recipient_channel(
    target: &PaneAgent,
    bound: Option<&AgentState>,
    scope_channel: Option<&LaneName>,
) -> Option<LaneName> {
    bound
        .and_then(AgentState::lane_name)
        .or_else(|| target.lane_name())
        .or_else(|| scope_channel.cloned())
}

/// The canonical rendered address of an agent — the inverse of `parse_target`.
///
/// Returns the shortest mention that names exactly this agent among `peers`:
/// role, explicit name, unique profile, unique kind, petname, scoped ordinal,
/// then session ID. With `include_channel`, a channelled agent appends
/// `#<channel>` and disambiguates within that channel. A grouped handle
/// (`include_channel = false`) scopes the same way under its channel's section
/// header.
///
/// A channel-less agent in ungrouped output has no `#<channel>` suffix to scope
/// it, so it must distinguish itself from *every* same-kind agent: the channel
/// ordinal cannot (it repeats across channels), so the handle falls to the
/// globally-unique petname, then a session-id selector. This keeps the handle a
/// round-tripping address even for an agent running outside any worktree.
pub fn agent_handle(agent: &AgentState, peers: &[&AgentState], include_channel: bool) -> String {
    let channel = Candidate::lane_label(agent);
    let suffix = include_channel && channel.is_some();
    // Channel context — the scope a bare `@<kind>` resolves within — comes from
    // the `#<channel>` suffix or, in grouped output, the section header. Only an
    // ungrouped channel-less handle has neither, so it must scope globally.
    let scoped = suffix || !include_channel;
    let base = handle_base(agent, peers, scoped);
    match channel {
        Some(channel) if suffix => format!("{base}#{channel}"),
        _ => base,
    }
}

/// Return the shortest address that resolves to an addressable agent from the reader's lane.
///
/// An agent outside this snapshot's addressable roster uses its session id when available, otherwise its full handle.
pub fn paste_address(
    agent: &AgentState,
    snapshot: &SidebarSnapshot,
    reader: &AddressContext,
) -> String {
    Roster::of(snapshot).paste_address(agent, reader)
}

/// Return an instance-scoped address for `agent` that a later same-kind,
/// same-role, or same-profile peer cannot widen: `@<name>#<lane>` (or `@<name>`
/// when `agent` has no lane), falling back to `@<session-id>`, pane id, and
/// `@<agent-id>` when no usable instance name resolves uniquely from `reader`.
pub fn instance_address(
    agent: &AgentState,
    snapshot: &SidebarSnapshot,
    reader: &AddressContext,
) -> String {
    Roster::of(snapshot).instance_address(agent, reader)
}

/// Whether an agent's name differs from its handle, the handle read without its `@`
/// and any `#lane` suffix.
pub fn name_differs(handle: &str, name: &str) -> bool {
    let handle = handle.trim_start_matches('@');
    let base = handle.split_once('#').map_or(handle, |(base, _)| base);
    base != name
}

/// `handle` as a reader sees it: `@handle (@name)` when the agent's name
/// [differs](name_differs) from it, the bare handle otherwise or when there is no
/// name. The result is prose, never an address to paste or parse.
pub fn handle_with_name(handle: &str, name: Option<&str>) -> String {
    match name {
        Some(name) if name_differs(handle, name) => format!("{handle} (@{name})"),
        _ => handle.to_owned(),
    }
}

/// The NAME cell of a table whose handle column holds `handle` bare: `@name` when the
/// name [differs](name_differs) from it, `-` otherwise or when there is no name.
pub fn name_column(handle: &str, name: Option<&str>) -> String {
    name.filter(|name| name_differs(handle, name))
        .map_or_else(|| "-".to_owned(), |name| format!("@{name}"))
}

/// [`agent_handle`] with the agent's name beside it when the two differ: how prose
/// names an agent. Never an address to paste or parse.
pub fn named_handle(agent: &AgentState, peers: &[&AgentState], include_channel: bool) -> String {
    handle_with_name(
        &agent_handle(agent, peers, include_channel),
        agent.name.as_deref(),
    )
}

/// The structured header for an agent-, subagent-, or harness-authored record.
///
/// Agent-authored text uses a stable reply handle and a profile or kind label,
/// taking live identity when visible and launch identity otherwise, and ends its
/// `From:` line with [`REPLY_WANTED_MARK`] when the sender wants a reply.
/// The user's own text and system-authored text stay verbatim.
pub(crate) fn record_header(record: &MessageRecord, peers: &[&AgentState]) -> Option<String> {
    header(
        &record.sender,
        record.reply_wanted,
        peers,
        record.channel.as_ref(),
    )
}

/// [`record_header`] for an unmarked sender.
#[cfg(test)]
pub(crate) fn message_header(
    sender: &MessageSender,
    peers: &[&AgentState],
    target_channel: Option<&LaneName>,
) -> Option<String> {
    header(sender, false, peers, target_channel)
}

fn header(
    sender: &MessageSender,
    reply_wanted: bool,
    peers: &[&AgentState],
    target_channel: Option<&LaneName>,
) -> Option<String> {
    if let MessageSender::Subagent { name, .. } = sender {
        return Some(format!("Type: SUBAGENT_REPORT\nFrom: @{name}\nContent:\n"));
    }
    if let MessageSender::Harness { notice } = sender {
        return Some(format!(
            "Type: {}\nFrom: @rimz\nContent:\n",
            notice.header_type()
        ));
    }
    let handle = agent_sender_handle(sender, peers, target_channel)?;
    let MessageSender::Agent { kind, profile, .. } = sender else {
        return None;
    };
    let (kind, profile) = live_sender(sender, peers).map_or((kind, profile.as_deref()), |agent| {
        (&agent.kind, agent.profile.as_deref())
    });
    let label = sender_label(&handle, profile, kind)
        .map(|label| format!(" ({label})"))
        .unwrap_or_default();
    let mark = if reply_wanted { REPLY_WANTED_MARK } else { "" };
    Some(format!(
        "Type: AGENT_MESSAGE\nFrom: {handle}{label}{mark}\nContent:\n"
    ))
}

fn live_sender<'a>(sender: &MessageSender, peers: &[&'a AgentState]) -> Option<&'a AgentState> {
    let MessageSender::Agent {
        name: Some(name), ..
    } = sender
    else {
        return None;
    };
    peers
        .iter()
        .copied()
        .find(|agent| agent.name.as_deref() == Some(name.as_str()))
}

/// The canonical handle used in an agent-authored message header.
pub fn agent_sender_handle(
    sender: &MessageSender,
    peers: &[&AgentState],
    target_channel: Option<&LaneName>,
) -> Option<String> {
    let MessageSender::Agent {
        kind,
        name,
        role,
        channel,
        ..
    } = sender
    else {
        return None;
    };
    let live = live_sender(sender, peers);
    let live_channel = live.and_then(AgentState::lane_name);
    let (kind, name, role, channel) = live.map_or(
        (kind, name.as_deref(), role.as_deref(), channel.as_ref()),
        |agent| {
            (
                &agent.kind,
                agent.name.as_deref(),
                agent.role.as_deref(),
                live_channel.as_ref(),
            )
        },
    );
    let include_channel = channel != target_channel;
    let channel = channel.map(LaneName::as_str);
    let mut handle = sender_handle(role, name, kind);
    if include_channel && let Some(channel) = channel.filter(|value| !value.is_empty()) {
        handle.push('#');
        handle.push_str(channel);
    }
    Some(handle)
}

/// Prefer role, explicit name, unique profile, unique kind, petname, scoped
/// ordinal, then session ID.
fn handle_base(agent: &AgentState, peers: &[&AgentState], scoped: bool) -> String {
    let lane = agent.lane_name();
    let scoped_peers = peers
        .iter()
        .filter(|peer| !scoped || peer.lane_name() == lane)
        .copied()
        .collect::<Vec<_>>();
    // Restart renders from an unchanged snapshot clone. Canonicalize that
    // clone first, then keep selector comparison pointer-exact below.
    let target_peer = scoped_peers
        .iter()
        .copied()
        .find(|peer| std::ptr::eq(*peer, agent))
        .or_else(|| scoped_peers.iter().copied().find(|peer| *peer == agent));
    let Some(target_peer) = target_peer else {
        return absent_agent_handle_base(agent, &scoped_peers, scoped);
    };
    let launch_occupants = launch_occupants(scoped_peers.iter().copied());
    candidate_handle_base(target_peer, &scoped_peers, &launch_occupants, scoped)
        .unwrap_or_else(|| format!("@{}", agent.agent_id))
}

fn candidate_handle_base<'a, C: Candidate<'a>>(
    agent: C,
    scoped_peers: &[C],
    launch_occupants: &[C],
    scoped: bool,
) -> Option<String> {
    let launch_occupant = launch_occupants.iter().any(|occupant| occupant.same(agent));
    let resolves_in = |text: &str, candidates: &[C]| {
        let selector = classify_selector(text);
        let exact = exact_session_match(&selector, candidates);
        let matches = if exact.is_empty() {
            select(&selector, candidates)
        } else {
            exact
        };
        matches.len() == 1 && matches.first().is_some_and(|matched| matched.same(agent))
    };
    if launch_occupant
        && let Some(role) = agent.role()
        && resolves_in(role, launch_occupants)
    {
        return Some(format!("@{role}"));
    }
    if let Some(name) = agent.name().filter(|_| agent.name_explicit())
        && resolves_in(name, scoped_peers)
    {
        return Some(format!("@{name}"));
    }
    if launch_occupant
        && let Some(profile) = agent.profile().map(crate::config::display_profile_name)
        && resolves_in(profile, launch_occupants)
    {
        return Some(format!("@{profile}"));
    }
    let ordinal = scoped
        .then(|| {
            agent
                .kind_ordinal()
                .map(|ordinal| format!("{}-{ordinal}", agent.kind()))
        })
        .flatten();
    let candidates = [
        Some(agent.kind()),
        agent.name(),
        ordinal.as_deref(),
        agent.session_id(),
    ];
    for candidate in candidates.into_iter().flatten() {
        if resolves_in(candidate, scoped_peers) {
            return Some(format!("@{candidate}"));
        }
    }
    None
}

/// Best-effort identity for a durable agent outside the live peer snapshot.
/// Condition records keep this historical label even though it cannot resolve
/// back through that live snapshot until the agent returns.
fn absent_agent_handle_base(
    agent: &AgentState,
    scoped_peers: &[&AgentState],
    scoped: bool,
) -> String {
    if let Some(role) = agent.role.as_deref()
        && scoped_peers
            .iter()
            .filter(|peer| peer.role.as_deref() == Some(role))
            .count()
            <= 1
    {
        return format!("@{role}");
    }
    if agent.name_explicit
        && let Some(name) = agent.name.as_deref()
    {
        return format!("@{name}");
    }
    if let Some(stored) = agent.profile.as_deref() {
        let profile = crate::config::display_profile_name(stored);
        let profile_rivals = scoped_peers
            .iter()
            .filter(|peer| {
                peer.profile
                    .as_deref()
                    .is_some_and(|peer| crate::config::display_profile_name(peer) == profile)
            })
            .count();
        let shadowed_by_name = scoped_peers
            .iter()
            .any(|peer| peer.name_explicit && peer.name.as_deref() == Some(profile));
        let known_kind = crate::agents::known_kinds().any(|kind| kind == profile);
        if profile_rivals <= 1 && !shadowed_by_name && !known_kind {
            return format!("@{profile}");
        }
    }
    if scoped_peers
        .iter()
        .filter(|peer| peer.kind == agent.kind)
        .count()
        <= 1
    {
        return format!("@{}", agent.kind);
    }
    if let Some(name) = agent.name.as_deref() {
        return format!("@{name}");
    }
    if scoped && let Some(ordinal) = agent.kind_ordinal {
        return format!("@{}-{ordinal}", agent.kind);
    }
    format!("@{}", agent.agent_id)
}

/// A deduplicated, quoted list of the channels a selector matches.
fn channel_list<'a, C: Candidate<'a>>(candidates: &[C]) -> String {
    let mut names: Vec<String> = candidates
        .iter()
        .map(|candidate| candidate.channel_label())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How many ambiguous candidates to spell out before collapsing the tail into
/// a `(+K more)` count — enough to disambiguate a real clash, never a fleet dump.
const CANDIDATE_CAP: usize = 8;

fn render_candidates<'a, C: Candidate<'a>>(candidates: &[C], pool: &[C]) -> String {
    render_candidate_addresses(candidates.iter().map(|candidate| candidate.address(pool)))
}

fn render_candidate_addresses(addresses: impl ExactSizeIterator<Item = String>) -> String {
    let count = addresses.len();
    let list = addresses.take(CANDIDATE_CAP).collect::<Vec<_>>().join(", ");
    let mut rendered = format!("{count} agents: {list}");
    let extra = count.saturating_sub(CANDIDATE_CAP);
    if extra > 0 {
        rendered.push_str(&format!(
            " (+{extra} more; `rimz agents list --all` lists agents)"
        ));
    }
    rendered
}

/// The bare selector behind a target, for did-you-mean: drop the leading `@`
/// sigil and any trailing `#channel`.
fn selector_of(raw: &str) -> &str {
    let without_channel = raw.split('#').next().unwrap_or(raw);
    without_channel.strip_prefix('@').unwrap_or(without_channel)
}

/// A short "did you mean" suffix for a target miss: live agent names close to
/// the selector by prefix, substring, or a shared name token (case-insensitive),
/// capped at three. Empty when nothing is close, so the error stays a bare
/// pointer to `rimz agents list`.
fn suggest_names<'a, C: Candidate<'a>>(raw: &str, candidates: &[C]) -> String {
    let selector = selector_of(raw).to_lowercase();
    if selector.is_empty() {
        return String::new();
    }
    let mut names: Vec<&str> = candidates
        .iter()
        .filter_map(|candidate| candidate.name())
        .filter(|name| {
            let lower = name.to_lowercase();
            lower.contains(&selector)
                || selector.contains(&lower)
                || shares_token(&lower, &selector)
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names.truncate(3);
    if names.is_empty() {
        return String::new();
    }
    let joined = names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(" (did you mean {joined}?)")
}

/// Whether two pet names share a meaningful `-`-delimited token, so
/// `swift-otter` suggests `otter-swift`. Tokens under three chars are too noisy
/// to match on.
fn shares_token(a: &str, b: &str) -> bool {
    a.split('-')
        .filter(|token| token.len() >= 3)
        .any(|token| b.split('-').any(|other| other == token))
}

pub mod selector;

#[cfg(test)]
mod tests;
