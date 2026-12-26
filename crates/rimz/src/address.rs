use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use crate::agents::AgentState;
use crate::agents::petname::sender_handle;
use crate::ids::{AgentKind, AgentSessionId, LaneName, PaneId, TeamInstanceId};
use crate::store::message::{MessageRecord, MessageSender, REPLY_WANTED_MARK};
use crate::store::snapshot::{PaneAgent, SidebarSnapshot, find_agent};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelOrigin {
    Stamped,
    Directory,
    Root,
    Explicit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressContext {
    pub channel: Option<LaneName>,
    pub origin: ChannelOrigin,
}

impl AddressContext {
    pub fn lane(&self) -> Option<LaneSelector> {
        if self.origin == ChannelOrigin::Root {
            return Some(LaneSelector::Trunk);
        }
        self.channel.clone().map(LaneSelector::Named)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaneSelector {
    Trunk,
    Named(LaneName),
}

impl LaneSelector {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.filter(|raw| !raw.is_empty()) {
            None | Some(LaneName::TRUNK) => Self::Trunk,
            Some(raw) => Self::Named(LaneName::dashed(raw)),
        }
    }

    pub fn is_trunk(&self) -> bool {
        matches!(self, Self::Trunk)
    }

    pub fn name(&self) -> Option<&LaneName> {
        match self {
            Self::Trunk => None,
            Self::Named(name) => Some(name),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Trunk => LaneName::TRUNK,
            Self::Named(name) => name.as_str(),
        }
    }

    pub fn same_lane(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Trunk, Self::Trunk) => true,
            (Self::Named(left), Self::Named(right)) => {
                self.holds(Some(right), false) || other.holds(Some(left), false)
            }
            _ => false,
        }
    }

    pub fn holds_record(&self, recorded: Option<&LaneName>) -> bool {
        let Some(recorded) = recorded else {
            return false;
        };
        match self {
            Self::Trunk => recorded.as_str() == LaneName::TRUNK,
            Self::Named(_) => self.holds(Some(recorded), false),
        }
    }

    fn holds(&self, name: Option<&LaneName>, trunk: bool) -> bool {
        match self {
            Self::Trunk => trunk,
            Self::Named(filter) if !trunk => {
                let dashed = crate::ids::dashed_name(filter.as_str());
                name.is_some_and(|name| name == filter || name.as_str() == dashed)
            }
            Self::Named(_) => false,
        }
    }
}

pub fn lane_label(agent: &AgentState) -> Option<String> {
    Candidate::lane_label(agent)
}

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
    pub fn ambiguous(target: &str, addresses: &[String]) -> Self {
        Self::Ambiguous {
            target: target.to_owned(),
            candidates: render_candidate_addresses(addresses.iter().cloned()),
        }
    }

    pub fn is_no_match(&self) -> bool {
        matches!(self, Self::NoMatch { .. } | Self::NoMatchInChannel { .. })
    }

    pub fn is_unresolved(&self) -> bool {
        self.is_no_match() || matches!(self, Self::PaneUnbound { .. })
    }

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

#[derive(Clone, Debug, PartialEq, Eq)]
enum AgentSelector {
    All,
    Leader,
    Kind(String),
    KindOrdinal(String, u32),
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Pane(PaneId),
    Mention {
        selector: AgentSelector,
        channel: Option<String>,
    },
}

trait Candidate<'a>: Copy {
    fn address(self, peers: &[Self]) -> String;
    fn same(self, other: Self) -> bool;
    fn kind(self) -> &'a str;
    fn kind_ordinal(self) -> Option<u32>;
    fn name(self) -> Option<&'a str>;
    fn name_explicit(self) -> bool;
    fn replaced(self) -> bool {
        false
    }
    fn profile(self) -> Option<&'a str>;
    fn role(self) -> Option<&'a str>;
    fn lane_name(self) -> Option<LaneName>;
    fn in_trunk(self) -> bool;
    fn session_id(self) -> Option<&'a str>;
    fn pane_id(self) -> Option<&'a PaneId>;

    fn lane_label(self) -> Option<String> {
        self.lane_name().map(String::from)
    }

    fn addressable_lane_label(self) -> Option<String> {
        let label = self.lane_label()?;
        self.in_lane(&LaneSelector::parse(Some(&label)))
            .then_some(label)
    }

    fn channel_label(self) -> String {
        self.lane_label()
            .unwrap_or_else(|| "no-worktree".to_owned())
    }

    fn in_lane(self, lane: &LaneSelector) -> bool {
        lane.holds(self.lane_name().as_ref(), self.in_trunk())
    }
}

impl<'a> Candidate<'a> for &'a AgentState {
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
        let channel = Candidate::addressable_lane_label(self);
        let lane = channel
            .as_deref()
            .map(|channel| LaneSelector::parse(Some(channel)));
        let scoped_peers = peers
            .iter()
            .copied()
            .filter(|peer| lane.as_ref().is_none_or(|lane| peer.in_lane(lane)))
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

#[cfg(any(test, feature = "testkit"))]
pub fn resolve_one<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
) -> Result<&'a AgentState, TargetErr> {
    resolve_agent(
        raw,
        worktree_flag,
        current_channel,
        &addressable_agents(snapshot),
    )
}

pub fn resolve_many<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
) -> Result<Vec<&'a AgentState>, TargetErr> {
    Roster::of(snapshot).resolve_many(raw, worktree_flag, current_channel)
}

type LaneCandidates<C> = (Option<LaneSelector>, Vec<C>, Vec<C>);

struct Pool<'p, C: Clone> {
    candidates: Cow<'p, [C]>,
    launch_candidates: Cow<'p, [C]>,
    lanes: RefCell<Vec<LaneCandidates<C>>>,
}

impl<'a, 'p, C: Candidate<'a>> Pool<'p, C> {
    fn new(
        candidates: impl Into<Cow<'p, [C]>>,
        launch_candidates: impl Into<Cow<'p, [C]>>,
    ) -> Self {
        Self {
            candidates: candidates.into(),
            launch_candidates: launch_candidates.into(),
            lanes: RefCell::default(),
        }
    }

    fn select_in_lane(&self, selector: &AgentSelector, lane: Option<&LaneSelector>) -> Vec<C> {
        let mut lanes = self.lanes.borrow_mut();
        let index = lanes
            .iter()
            .position(|(known, ..)| known.as_ref() == lane)
            .unwrap_or_else(|| {
                lanes.push((
                    lane.cloned(),
                    channel_candidates(&self.candidates, lane),
                    channel_candidates(&self.launch_candidates, lane),
                ));
                lanes.len() - 1
            });
        let (_, in_lane, launch_in_lane) = &lanes[index];
        select_with_launch_candidates(selector, in_lane, launch_in_lane)
    }

    fn resolve(
        &self,
        raw: &str,
        worktree_flag: Option<&str>,
        current_channel: &AddressContext,
    ) -> Result<Vec<C>, TargetErr> {
        match parse_target(raw)? {
            Target::Pane(pane) => {
                resolve_by_pane(raw, &pane, &self.launch_candidates).map(|one| vec![one])
            }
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
                let exact_session = exact_session_match(&selector, &self.candidates);
                match exact_session.as_slice() {
                    [one] => return Ok(vec![*one]),
                    [] => {}
                    many => {
                        return Err(TargetErr::Ambiguous {
                            target: raw.to_owned(),
                            candidates: render_candidates(many, &self.candidates),
                        });
                    }
                }
                let matches = self.select_in_lane(&selector, lane.as_ref());
                if !matches.is_empty() {
                    return Ok(matches);
                }
                Err(no_match_error(
                    &self.candidates,
                    &self.launch_candidates,
                    raw,
                    &selector,
                    lane.as_ref(),
                    origin,
                    worktree_flag.is_some(),
                ))
            }
        }
    }
}

struct Roster<'a> {
    snapshot: &'a SidebarSnapshot,
    pool: Pool<'a, &'a AgentState>,
}

impl<'a> Roster<'a> {
    fn of(snapshot: &'a SidebarSnapshot) -> Self {
        let candidates = addressable_agents(snapshot);
        let launch_candidates = launch_occupants(candidates.iter().copied());
        Self {
            snapshot,
            pool: Pool::new(candidates, launch_candidates),
        }
    }

    fn candidates(&self) -> &[&'a AgentState] {
        &self.pool.candidates
    }

    fn resolve_many(
        &self,
        raw: &str,
        worktree_flag: Option<&str>,
        current_channel: &AddressContext,
    ) -> Result<Vec<&'a AgentState>, TargetErr> {
        self.pool.resolve(raw, worktree_flag, current_channel)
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

    fn paste_address(&self, agent: &AgentState, reader: &AddressContext) -> String {
        let peers = self.candidates();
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
            .map(|name| match Candidate::addressable_lane_label(agent) {
                Some(lane) => format!("@{name}#{lane}"),
                None => format!("@{name}"),
            });
        let session = agent.session_id().map(|id| format!("@{id}"));
        let fallback = format!("@{}", agent.agent_id);
        if !self.candidates().contains(&agent) {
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

pub(crate) fn resolve_agents<'a>(
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    candidates: &[&'a AgentState],
) -> Result<Vec<&'a AgentState>, TargetErr> {
    let launch_candidates = launch_occupants(candidates.iter().copied());
    Pool::new(candidates, launch_candidates).resolve(raw, worktree_flag, current_channel)
}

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

pub(crate) fn resolve_targets<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
) -> Result<Vec<&'a PaneAgent>, TargetErr> {
    let candidates: Vec<&PaneAgent> = snapshot.agent_panes.iter().collect();
    Pool::new(&candidates, &candidates).resolve(raw, worktree_flag, current_channel)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PaneBinding<'snapshot, 'pane> {
    pub pane: &'pane PaneAgent,
    pub agent: Option<&'snapshot AgentState>,
    pub exact_agent: Option<&'snapshot AgentState>,
}

impl PaneBinding<'_, '_> {
    pub(crate) fn matches_agent(&self, agent: &AgentState) -> bool {
        self.agent
            .is_some_and(|bound| bound.card_ref().matches(agent.card_ref()))
    }
}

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

pub fn addressable_agents(snapshot: &SidebarSnapshot) -> Vec<&AgentState> {
    snapshot
        .agents
        .iter()
        .filter(|agent| !agent.is_provider_subagent())
        .filter(|agent| !shadowed_by_pane_owner(snapshot, agent))
        .collect()
}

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

pub fn is_pane_target(raw: &str) -> bool {
    raw.split_once('#')
        .map_or(raw, |(head, _)| head)
        .contains(':')
}

pub fn require_mention(raw: &str) -> Result<(), TargetErr> {
    if is_pane_target(raw) || raw.starts_with('@') {
        return Ok(());
    }
    Err(TargetErr::MissingSigil {
        target: raw.to_owned(),
    })
}

pub fn is_leader(raw: &str) -> bool {
    matches!(
        parse_target(raw),
        Ok(Target::Mention {
            selector: AgentSelector::Leader,
            ..
        })
    )
}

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

pub fn resolve_leader<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    project_root: Option<&Path>,
) -> Result<&'a AgentState, TargetErr> {
    let machine = crate::config::MachineConfig::load_lenient();
    resolve_leader_with(snapshot, raw, worktree_flag, current_channel, |cohort| {
        crate::config::effective::load_team_leader_seat(
            &machine,
            project_root,
            cohort.team(),
            cohort
                .members
                .iter()
                .map(|member| member.profile.as_deref()),
        )
    })
}

fn resolve_leader_with<'a>(
    snapshot: &'a SidebarSnapshot,
    raw: &str,
    worktree_flag: Option<&str>,
    current_channel: &AddressContext,
    load_leader_seat: impl FnOnce(
        &TeamCohort<'_>,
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
    let scope = || {
        lane.as_ref().map_or_else(
            || "in this room".to_owned(),
            |l| format!("in #{}", l.label()),
        )
    };
    let peers = addressable_agents(snapshot);
    let all_cohorts = team_cohorts(peers.iter().copied());
    let cohorts = match lane.as_ref() {
        Some(lane) => team_cohorts(channel_candidates(&peers, Some(lane))),
        None => all_cohorts.clone(),
    };
    if cohorts.is_empty() {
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
            scope: scope(),
            fix,
        });
    }
    if cohorts.len() > 1 {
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
            scope: scope(),
            cohorts: cohort_list,
            fix,
        });
    }
    let cohort = &cohorts[0];
    let member_handles = |members: &[&AgentState]| {
        members
            .iter()
            .map(|member| agent_handle(member, &peers, true))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let unavailable = |reason| TargetErr::TeamLeaderUnavailable {
        target: raw.to_owned(),
        instance: Box::new(cohort.instance.clone()),
        reason,
        fix: format!(
            "name a live member directly: {}",
            member_handles(&cohort.members)
        ),
    };
    let seat = match load_leader_seat(cohort) {
        Ok(Some(seat)) => seat,
        Ok(None) => return Err(unavailable("is no longer configured".to_owned())),
        Err(detail) => return Err(unavailable(format!("failed to load ({detail})"))),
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
            candidates: member_handles(many),
        }),
    }
}

fn leader_holders<'a>(
    members: &[&'a AgentState],
    seat: &crate::config::effective::TeamLeaderSeat,
) -> Vec<&'a AgentState> {
    prefer_claimed(
        members
            .iter()
            .copied()
            .filter(|member| seat.matches_member(member.role.as_deref(), member.launch_ordinal))
            .collect(),
    )
}

pub(crate) fn is_broadcast(raw: &str) -> bool {
    matches!(
        parse_target(raw),
        Ok(Target::Mention {
            selector: AgentSelector::All,
            ..
        })
    )
}

pub(crate) fn group_prefixed(raw: &str, text: &str) -> String {
    format!("@{}, {text}", selector_of(raw))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateMention {
    pub selector: String,
    pub channel: Option<String>,
}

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

pub fn parse_selector(raw: &str) -> Result<(String, Option<String>), TargetErr> {
    match parse_target(raw)? {
        Target::Pane(_) => Ok((raw.to_owned(), None)),
        Target::Mention { selector, channel } => Ok((selector_text(&selector), channel)),
    }
}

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
    if is_pane_target(raw) {
        let pane = PaneId::parse(raw).map_err(|err| TargetErr::InvalidPaneId(err.to_string()))?;
        return Ok(Target::Pane(pane));
    }
    let (agent_part, channel) = match raw.split_once('#') {
        Some((agent, chan)) if !chan.is_empty() => (agent, Some(chan.to_owned())),
        _ => (raw, None),
    };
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

impl AgentSelector {
    const fn tiers(&self) -> &'static [SelectorTier] {
        match self {
            Self::All => &[SelectorTier::All],
            Self::Leader => &[],
            Self::Kind(_) => &[SelectorTier::Role, SelectorTier::Kind],
            Self::KindOrdinal(..) => &[SelectorTier::KindOrdinal],
            Self::NameOrSession(_) => &[
                SelectorTier::Role,
                SelectorTier::ExplicitName,
                SelectorTier::Profile,
                SelectorTier::Name,
                SelectorTier::SessionPrefix,
            ],
        }
    }
}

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
        matches = prefer_claimed(matches);
    }
    matches
}

fn winning_tier<'a, C: Candidate<'a>>(
    selector: &AgentSelector,
    candidates: &[C],
) -> Option<SelectorTier> {
    selector.tiers().iter().copied().find(|&tier| {
        candidates
            .iter()
            .copied()
            .any(|candidate| tier_matches(tier, selector, candidate))
    })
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

fn is_claimed<'a, C: Candidate<'a>>(candidate: C) -> bool {
    candidate.session_id().is_some() || candidate.pane_id().is_some()
}

fn prefer_claimed<'a, C: Candidate<'a>>(mut candidates: Vec<C>) -> Vec<C> {
    candidates.retain(|candidate| !candidate.replaced());
    let claimed_lanes: Vec<String> = candidates
        .iter()
        .copied()
        .filter(|candidate| is_claimed(*candidate))
        .map(|candidate| candidate.channel_label())
        .collect();
    candidates.retain(|candidate| {
        is_claimed(*candidate) || !claimed_lanes.contains(&candidate.channel_label())
    });
    candidates
}

pub fn role_holders<'a>(
    members: impl IntoIterator<Item = &'a AgentState>,
    role: &str,
) -> Vec<&'a AgentState> {
    prefer_claimed(
        members
            .into_iter()
            .filter(|member| member.role.as_deref() == Some(role))
            .collect(),
    )
}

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
                let lane = candidate.addressable_lane_label()?;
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
                channel: lane.label().to_owned(),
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

#[derive(Clone, Debug)]
pub struct TeamCohort<'a> {
    pub instance: TeamInstanceId,
    pub members: Vec<&'a AgentState>,
}

impl<'a> TeamCohort<'a> {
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
            .unwrap_or_else(|| {
                // `team_cohorts` only creates cohorts after inserting a live member.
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

    pub fn channel(&self) -> &str {
        self.instance.lane_text()
    }

    pub fn unique_leader_address(&self, cohorts: &[Self]) -> Option<String> {
        let lane = self.instance.lane()?;
        let selector = LaneSelector::parse(Some(lane.as_str()));
        let in_selector = |cohort: &Self| {
            cohort
                .members
                .iter()
                .any(|member| member.in_lane(&selector))
        };
        (in_selector(self) && cohorts.iter().filter(|other| in_selector(other)).count() == 1)
            .then(|| format!("@leader#{lane}"))
    }

    pub fn contains(&self, agent: &AgentState) -> bool {
        self.members
            .iter()
            .any(|member| member.kind == agent.kind && member.agent_id == agent.agent_id)
    }

    pub fn in_worktree(&self, worktree: &std::path::Path) -> bool {
        self.members.iter().all(|member| {
            member.worktree_path.as_deref().is_some_and(|path| {
                crate::utils::path::normalize_path_lexical(std::path::Path::new(path)) == worktree
            })
        })
    }

    pub fn board_checkout(&self) -> Option<std::path::PathBuf> {
        self.members
            .first()
            .and_then(|agent| agent.worktree_path.as_deref())
            .map(std::path::PathBuf::from)
            .filter(|path| self.in_worktree(&crate::utils::path::normalize_path_lexical(path)))
    }
}

fn launch_groups<'a>(agents: impl IntoIterator<Item = &'a AgentState>) -> Vec<Vec<&'a AgentState>> {
    let mut groups: Vec<Vec<&AgentState>> = Vec::new();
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

pub(crate) fn launch_rows<'a, 'key>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    keys: impl IntoIterator<Item = (&'key AgentKind, &'key AgentSessionId)>,
) -> Vec<&'a AgentState> {
    let mut rows = BTreeMap::new();
    for (kind, id) in keys {
        for member in crate::agents::state::launch_members(agents.clone(), kind, id) {
            rows.entry((&member.kind, &member.agent_id))
                .or_insert(member);
        }
    }
    rows.into_values().collect()
}

pub fn launch_row<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    kind: &AgentKind,
    id: &AgentSessionId,
) -> Option<&'a AgentState> {
    let members = crate::agents::state::launch_holder(&crate::agents::state::launch_members(
        agents, kind, id,
    ));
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

pub fn launched_children<'a>(agents: &'a [AgentState], parent: &AgentState) -> Vec<&'a AgentState> {
    let members = crate::agents::state::launch_members(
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

pub fn agent_handle(agent: &AgentState, peers: &[&AgentState], include_channel: bool) -> String {
    let channel = Candidate::addressable_lane_label(agent);
    let suffix = include_channel && channel.is_some();
    let scoped = suffix || !include_channel;
    let base = handle_base(agent, peers, scoped);
    match channel {
        Some(channel) if suffix => format!("{base}#{channel}"),
        _ => base,
    }
}

pub fn paste_address(
    agent: &AgentState,
    snapshot: &SidebarSnapshot,
    reader: &AddressContext,
) -> String {
    Roster::of(snapshot).paste_address(agent, reader)
}

pub fn instance_address(
    agent: &AgentState,
    snapshot: &SidebarSnapshot,
    reader: &AddressContext,
) -> String {
    Roster::of(snapshot).instance_address(agent, reader)
}

pub fn name_differs(handle: &str, name: &str) -> bool {
    let handle = handle.trim_start_matches('@');
    let base = handle.split_once('#').map_or(handle, |(base, _)| base);
    base != name
}

pub fn handle_with_name(handle: &str, name: Option<&str>) -> String {
    match name {
        Some(name) if name_differs(handle, name) => format!("{handle} (@{name})"),
        _ => handle.to_owned(),
    }
}

pub fn name_column(handle: &str, name: Option<&str>) -> String {
    name.filter(|name| name_differs(handle, name))
        .map_or_else(|| "-".to_owned(), |name| format!("@{name}"))
}

pub fn named_handle(agent: &AgentState, peers: &[&AgentState], include_channel: bool) -> String {
    handle_with_name(
        &agent_handle(agent, peers, include_channel),
        agent.name.as_deref(),
    )
}

pub(crate) fn record_header(record: &MessageRecord, peers: &[&AgentState]) -> Option<String> {
    header(
        &record.sender,
        record.reply_wanted,
        peers,
        record.channel.as_ref(),
    )
}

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

fn sender_label<'a>(
    handle: &str,
    profile: Option<&'a str>,
    kind: &'a AgentKind,
) -> Option<&'a str> {
    let label = profile
        .filter(|value| !value.is_empty())
        .map_or_else(|| kind.as_str(), crate::config::display_profile_name);
    let base = selector_of(handle);
    let role = profile
        .and_then(|profile| profile.split_once('.'))
        .map(|(_, role)| role);
    (label != base && role != Some(base)).then_some(label)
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
    let live_channel = live.and_then(Candidate::addressable_lane_label);
    if let Some(agent) = live
        && live_channel.is_none()
        && Candidate::lane_name(agent).is_some()
        && let Some(session_id) = Candidate::session_id(agent)
    {
        return Some(format!("@{session_id}"));
    }
    let (kind, name, role, channel) = live.map_or(
        (
            kind,
            name.as_deref(),
            role.as_deref(),
            channel.as_ref().map(LaneName::as_str),
        ),
        |agent| {
            (
                &agent.kind,
                agent.name.as_deref(),
                agent.role.as_deref(),
                live_channel.as_deref(),
            )
        },
    );
    let include_channel = channel != target_channel.map(LaneName::as_str);
    let mut handle = sender_handle(role, name, kind);
    if include_channel && let Some(channel) = channel.filter(|value| !value.is_empty()) {
        handle.push('#');
        handle.push_str(channel);
    }
    Some(handle)
}

fn handle_base(agent: &AgentState, peers: &[&AgentState], scoped: bool) -> String {
    let lane = agent.lane_name();
    let in_trunk = agent.in_trunk();
    let selector = scoped
        .then(|| Candidate::addressable_lane_label(agent))
        .flatten()
        .map(|label| LaneSelector::parse(Some(&label)));
    let scoped_peers = peers
        .iter()
        .filter(|peer| {
            !scoped
                || selector.as_ref().map_or_else(
                    || peer.lane_name() == lane && peer.in_trunk() == in_trunk,
                    |selector| peer.in_lane(selector),
                )
        })
        .copied()
        .collect::<Vec<_>>();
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
    let resolves = |text: &str| {
        let selector = classify_selector(text);
        let exact = exact_session_match(&selector, scoped_peers);
        let matches = if exact.is_empty() {
            select_with_launch_candidates(&selector, scoped_peers, launch_occupants)
        } else {
            exact
        };
        matches.len() == 1 && matches.first().is_some_and(|matched| matched.same(agent))
    };
    if launch_occupant
        && let Some(role) = agent.role()
        && resolves(role)
    {
        return Some(format!("@{role}"));
    }
    if let Some(name) = agent.name().filter(|_| agent.name_explicit())
        && resolves(name)
    {
        return Some(format!("@{name}"));
    }
    if launch_occupant
        && let Some(profile) = agent.profile().map(crate::config::display_profile_name)
        && resolves(profile)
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
        if resolves(candidate) {
            return Some(format!("@{candidate}"));
        }
    }
    None
}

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

fn selector_of(raw: &str) -> &str {
    let without_channel = raw.split('#').next().unwrap_or(raw);
    without_channel.strip_prefix('@').unwrap_or(without_channel)
}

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

fn shares_token(a: &str, b: &str) -> bool {
    a.split('-')
        .filter(|token| token.len() >= 3)
        .any(|token| b.split('-').any(|other| other == token))
}

pub mod closed;
pub mod selector;

#[cfg(test)]
mod tests;
