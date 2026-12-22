//! Sidebar row data model: shared row identity plus the kind-specific card
//! payload the renderer paints.

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::context::reading::{
    CallSplit, ContextFill, JoinedContextReading, RetiredReadings, join_context_readings,
};
use crate::agents::lifecycle::TurnPhase;
use crate::agents::state::select_activity_description;
use crate::agents::{
    AgentContext, AgentUsageSummary, BackgroundShell, PendingWait, PendingWaitClass,
};
use crate::agents::{AgentStatus, ContextSeverity};
use crate::config::ContextMeterScale;
use crate::ids::{AgentKind, AgentSessionId, Lane, LaneName, PaneId};
use crate::pane::PaneRef;

/// One frame-admitted sidebar row. The base names the row and pane; [`RowCard`]
/// carries the fields that make sense for the row kind. Serde flattens the card
/// so JSON keeps the existing flat `row_kind` key and field names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarRow {
    pub id: String,
    pub name: String,
    pub pane: Option<PaneRef>,
    pub worktree_path: Option<String>,
    /// [`AgentState::lane_checkout`](crate::agents::AgentState::lane_checkout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The agent row's stored lane; absent for a process row and a row an
    /// older binary wrote before lanes were stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<Lane>,
    /// Shared pending-look state: the row has an open unread episode not reached
    /// by any read receipt. The producer opens/prunes episodes in `unread.json`;
    /// every snapshot fold derives this bit from that file plus read marks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
    /// Producer-stamped staleness: this row's latest activity has aged past the
    /// inactive window, sinking calm and parked rows beneath hot work.
    /// Actionable rows are exempt; unread does not change this sink. Process
    /// rows age from their pane's birth; after an agent exits, from the card's
    /// last activity when it had cooled, else from the exit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inactive: bool,
    /// Producer-stamped archive sink: this row has aged past the archive
    /// window, so it parks below hot and warm rows. Actionable rows are exempt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    /// Producer-stamped fixed-point attention score in milli-units for every
    /// presentation sort after the fold.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attention_score: u32,
    /// Birth, an inherited shell slot, or the last displayed top/calm crossing
    /// for an agent; the pane's retained order stamp for a process row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_at_ms: Option<i64>,
    pub last_activity: Timestamp,
    #[serde(flatten)]
    pub card: RowCard,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl SidebarRow {
    pub fn lane_path(&self) -> Option<&str> {
        self.checkout.as_deref().or(self.worktree_path.as_deref())
    }
    pub fn pane_ids(&self) -> impl Iterator<Item = &PaneId> {
        self.pane
            .as_ref()
            .map(|pane| &pane.pane_id)
            .into_iter()
            .chain(
                self.sub_agents()
                    .iter()
                    .filter_map(|child| child.pane.as_ref()),
            )
    }

    pub fn is_agent(&self) -> bool {
        matches!(self.card, RowCard::Agent(_))
    }

    pub fn is_process(&self) -> bool {
        matches!(self.card, RowCard::Process(_))
    }

    pub fn as_agent(&self) -> Option<&AgentCard> {
        match &self.card {
            RowCard::Agent(card) => Some(card.as_ref()),
            RowCard::Process(_) => None,
        }
    }

    /// Return a writable agent card, cloning it if it is shared.
    pub fn as_agent_mut(&mut self) -> Option<&mut AgentCard> {
        match &mut self.card {
            RowCard::Agent(card) => Some(Arc::make_mut(card)),
            RowCard::Process(_) => None,
        }
    }

    pub fn as_process(&self) -> Option<&ProcessCard> {
        match &self.card {
            RowCard::Agent(_) => None,
            RowCard::Process(card) => Some(card),
        }
    }

    pub fn as_process_mut(&mut self) -> Option<&mut ProcessCard> {
        match &mut self.card {
            RowCard::Agent(_) => None,
            RowCard::Process(card) => Some(card),
        }
    }

    pub fn launch_cohort(&self) -> Option<&str> {
        let agent = self.as_agent()?;
        agent.team.as_deref().or(agent.launch_group.as_deref())
    }

    pub fn team(&self) -> Option<&str> {
        self.as_agent()?.team.as_deref()
    }

    /// The name to display on the card and in notifications: the agent's handle
    /// (role, explicit name, or profile) when set, else `name` — the kind for
    /// an agent row, the command for a process row.
    pub fn display_name(&self) -> &str {
        self.as_agent()
            .and_then(|card| card.handle.as_deref())
            .unwrap_or(&self.name)
    }

    /// The status the row displays, including a current waiting subagent's
    /// projection through the precedence ladder. A decision about attention
    /// (bucket counts, ranking, the needs-you filter) reads
    /// [`Self::attention_status`] instead: a provider-native child's `!` lifts
    /// its parent only there.
    pub fn status(&self) -> Option<AgentStatus> {
        self.as_agent().map(|agent| agent.status)
    }

    pub fn status_head(&self) -> crate::config::AnimationRole {
        match &self.card {
            RowCard::Agent(agent) => {
                if agent.compacting && !agent.status.is_actionable() {
                    crate::config::AnimationRole::Compacting
                } else if agent.status == AgentStatus::Running
                    && (matches!(agent.phase, TurnPhase::Idle | TurnPhase::Parked)
                        || agent
                            .sub_agents
                            .iter()
                            .any(SidebarSubAgent::holds_parent_turn))
                {
                    crate::config::AnimationRole::Delegating
                } else {
                    crate::theme::agent_phase_head(agent.status, agent.phase)
                }
            }
            RowCard::Process(process) => {
                if process.foreign_user.is_some() && process.state.is_idle() {
                    crate::config::AnimationRole::Working
                } else {
                    process.state.status_head()
                }
            }
        }
    }

    /// Real activity for this agent's own provider session. `last_activity`
    /// after the child fold answers "when did this agent or its delegated work
    /// last move", which every stall, sink, ranking, and unread reader wants;
    /// a parent waiting on subagent reports is silent to its provider the whole
    /// time its children tick, and this is the real-work origin
    /// [`Self::idle_since`] raises by cache requests. Process rows have no
    /// delegated work, so they fall through to the row clock.
    pub fn own_last_activity(&self) -> Timestamp {
        self.as_agent()
            .and_then(|agent| agent.own_last_activity)
            .unwrap_or(self.last_activity)
    }

    /// The displayed idle origin. At rest it is the cache clock's last request, pings
    /// included, even when the turn's end came later: the age the cache has. In a turn or
    /// an ask, and without a request stamp, it is own activity or a later request. A
    /// subagent's wait counts as the parent's own status, not as an ask of its own.
    pub fn idle_since(&self) -> Timestamp {
        let own = self.own_last_activity();
        let Some(agent) = self.as_agent() else {
            return own;
        };
        let Some(request) = agent.cache.and_then(|clock| clock.last_request_at) else {
            return own;
        };
        let in_turn = match &agent.delegated_wait {
            Some(wait) => wait.own_turn_running,
            None => matches!(agent.status, AgentStatus::Running | AgentStatus::Waiting),
        };
        if in_turn { own.max(request) } else { request }
    }

    /// Status that determines row-level attention. A current waiting child
    /// already turns the parent's displayed status to `waiting` through the
    /// precedence ladder; a provider-native child's failure lifts the parent
    /// card here without changing its displayed lifecycle status, and the
    /// parent's own actionable status takes precedence.
    pub fn attention_status(&self) -> Option<AgentStatus> {
        let status = self.status()?;
        if status.is_actionable() {
            return Some(status);
        }
        let agent = self.as_agent()?;
        if agent
            .current_sub_agents()
            .any(|child| child.provider_native && child.status == AgentStatus::Failed)
        {
            return Some(AgentStatus::Failed);
        }
        Some(status)
    }

    /// Pane for an attention jump, focus suppression, and answering-pane read
    /// receipts: the marked waiting subagent's live pane when a pane-backed
    /// child turned this parent row to `waiting`, otherwise the row's own pane.
    /// Ordinary card focus keeps using the row pane.
    pub fn attention_pane(&self) -> Option<&PaneId> {
        if let Some(pane) = self.delegated_wait().and_then(|wait| wait.pane.as_ref()) {
            return Some(pane);
        }
        self.pane.as_ref().map(|pane| &pane.pane_id)
    }

    pub fn phase(&self) -> TurnPhase {
        self.as_agent().map_or(TurnPhase::Idle, |agent| agent.phase)
    }

    pub fn task(&self) -> Option<&str> {
        self.as_agent().and_then(|agent| agent.task.as_deref())
    }

    pub fn model(&self) -> Option<&str> {
        self.as_agent().and_then(|agent| agent.model.as_deref())
    }

    pub fn turn_error_label(&self) -> Option<&str> {
        self.as_agent()
            .and_then(|agent| agent.turn_error_label.as_deref())
    }

    /// The waiting subagent that turned this parent row to `waiting`, if any.
    pub fn delegated_wait(&self) -> Option<&crate::agents::DelegatedWait> {
        self.as_agent()
            .and_then(|agent| agent.delegated_wait.as_ref())
    }

    pub fn sub_agents(&self) -> &[SidebarSubAgent] {
        self.as_agent()
            .map_or(&[], |agent| agent.sub_agents.as_slice())
    }

    pub fn process_state(&self) -> Option<ProcessState> {
        self.as_process().map(|process| process.state)
    }

    pub fn process_is_busy(&self) -> bool {
        self.as_process()
            .is_some_and(|process| process.state == ProcessState::Busy)
    }

    pub fn context_window(&self) -> Option<u64> {
        let default_window =
            crate::agents::context::ResolvedContextLimits::default_window(self.name.as_str());
        self.as_agent()
            .and_then(|agent| agent.context_window().or(default_window))
            .filter(|window| *window > 0)
    }

    pub fn context_fill(&self) -> Option<ContextFill> {
        let default_window =
            crate::agents::context::ResolvedContextLimits::default_window(self.name.as_str());
        self.as_agent()?.context_fill_with_default(default_window)
    }

    pub(crate) fn context_meter(&self, scale: ContextMeterScale) -> ContextMeterReading {
        let Some(agent) = self.as_agent() else {
            return ContextMeterReading::default();
        };
        let limits = crate::agents::context::ResolvedContextLimits::for_kind(
            self.name.as_str(),
            agent.context_window(),
            agent.auto_compact,
            agent.usage.context_capacity,
            agent.context.as_ref(),
        );
        agent.context_meter_with(limits, scale)
    }

    pub(crate) fn display_model(&self) -> Option<crate::agents::model_display::RenderedModel> {
        let agent = self.as_agent()?;
        let context = agent.context.as_ref();
        crate::agents::model_display::RenderedModel::from_observation(
            self.name.as_str(),
            context.and_then(|context| context.model_display_name.as_deref()),
            context.and_then(|context| context.model_id.as_deref()),
            agent.model.as_deref(),
        )
    }

    pub(crate) fn display_reasoning(&self) -> Option<&str> {
        let agent = self.as_agent()?;
        let context = agent.context.as_ref();
        context
            .and_then(|context| context.effort.as_deref())
            .filter(|effort| !effort.is_empty())
            .or_else(|| agent.effort.as_deref().filter(|effort| !effort.is_empty()))
            .or_else(|| {
                (context.and_then(|context| context.thinking_enabled) == Some(true))
                    .then_some("thinking")
            })
    }

    pub(crate) fn has_empty_context_meter(&self, scale: ContextMeterScale) -> bool {
        if self
            .as_agent()
            .is_some_and(|card| card.compacted_unmeasured)
        {
            return false;
        }
        self.context_meter(scale).is_empty()
    }

    pub(crate) fn has_active_cache(&self, scale: ContextMeterScale) -> bool {
        self.as_agent()
            .is_some_and(|agent| !agent.compacted_since_prompt)
            && !self.has_empty_context_meter(scale)
    }

    pub fn call_split(&self) -> Option<RowCallSplit> {
        self.as_agent().and_then(AgentCard::call_split)
    }

    pub(crate) fn card_value_state(
        &self,
        value: crate::agents::CardValue,
        reported: bool,
    ) -> crate::agents::ValueState {
        if self.as_agent().is_none() {
            return crate::agents::ValueState::Unsupported;
        }
        crate::agents::value_state_for_kind(
            self.name.as_str(),
            crate::agents::ValueClass::Card(value),
            reported,
        )
    }

    pub fn value_state(
        &self,
        value: crate::agents::CardValue,
        now: Timestamp,
    ) -> crate::agents::ValueState {
        let Some(agent) = self.as_agent() else {
            return crate::agents::ValueState::Unsupported;
        };
        let reported = match value {
            crate::agents::CardValue::ContextGauge => {
                self.context_meter(ContextMeterScale::Window).has_percent()
            }
            crate::agents::CardValue::ContextTokens => {
                let fill = self.context_fill();
                let session_usage = agent
                    .context
                    .as_ref()
                    .and_then(|context| context.tokens.as_ref())
                    .and_then(|tokens| tokens.session_usage.as_ref());
                fill.is_some_and(|fill| fill.tokens().is_some() || fill.call().is_some())
                    || session_usage.is_some()
            }
            crate::agents::CardValue::Model => self.display_model().is_some(),
            crate::agents::CardValue::Effort => self.display_reasoning().is_some(),
            crate::agents::CardValue::ContextWindow => agent.context_window().is_some(),
            crate::agents::CardValue::Cost => agent.cost_usd().is_some(),
            crate::agents::CardValue::Description => {
                agent.permission_tool().is_some()
                    || agent.plan_excerpt().is_some()
                    || agent.open_ask().is_some()
                    || !matches!(agent.description(now), CardDescription::None)
            }
            crate::agents::CardValue::CacheGuidance => {
                self.has_active_cache(ContextMeterScale::Window)
                    && agent.cache.is_some_and(|clock| !clock.assumed)
            }
            crate::agents::CardValue::QueuedQuestion => agent.queued_question().is_some(),
            crate::agents::CardValue::CurrentTool => agent.current_tool().is_some(),
            crate::agents::CardValue::PermissionTool => agent.permission_tool().is_some(),
            crate::agents::CardValue::PlanBody => agent.plan_excerpt().is_some(),
            crate::agents::CardValue::LivePermissionMode => agent.live_permission_mode().is_some(),
            crate::agents::CardValue::SessionEndReason => agent.predecessor_end_reason().is_some(),
            crate::agents::CardValue::RequestRetry => agent.request_retry().is_some(),
        };
        self.card_value_state(value, reported)
    }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct ContextMeterReading {
    pub(crate) window: Option<u64>,
    pub(crate) capacity: Option<u64>,
    pub(crate) compact_at: Option<u64>,
    pub(crate) percent: Option<u8>,
    pub(crate) precise_percent: Option<f64>,
    pub(crate) estimated_percent: Option<f64>,
}

impl ContextMeterReading {
    pub(crate) fn has_percent(&self) -> bool {
        self.percent.is_some() || self.precise_percent.is_some() || self.estimated_percent.is_some()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.precise_percent
            .or(self.estimated_percent)
            .unwrap_or_else(|| f64::from(self.percent.unwrap_or(0)))
            == 0.0
    }
}

/// A live agent pane the producer bound during the pane fold: a running agent
/// CLI and the pane it occupies. Built at the binding site, so command
/// resolution (`message --steer`) addresses exactly the live agent panes the
/// producer saw. A bound session carries its `agent_id`, pet name, and ordinal;
/// a wired pane before its session binds carries only its kind and pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneAgent {
    /// [`AgentState::lane_checkout`](crate::agents::AgentState::lane_checkout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether `name` is a user-chosen launch handle rather than a minted
    /// petname. Bound panes use it to keep delivery resolution aligned with
    /// rendered handles.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub name_explicit: bool,
    /// The `agents/` profile the bound session launched as, copied from the
    /// rollup so a bound agent answers to `@<profile>` through its pane. `None`
    /// for a sessionless pane or a bare-kind launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The bound session's current routing role. A superseded or failed-startup
    /// molt holder yields it, keeping pane delivery aligned with durable role
    /// resolution. Also `None` for a sessionless pane or roleless launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Routing lane copied from the bound session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The lane's is-trunk reading; a pane without a lane is not in trunk.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_lane: bool,
    /// The bound session's stored lane, or the sessionless pane's row lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<Lane>,
    /// The bound session, or `None` for a wired pane with no session yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentSessionId>,
    pub pane_id: PaneId,
    /// Live pane root process id from the producer's pane frame, when the
    /// backend probe reported one. Best-effort advisory metadata for
    /// process-tree metrics; never a correctness signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
}

impl PaneAgent {
    pub fn lane_path(&self) -> Option<&str> {
        self.checkout.as_deref().or(self.worktree_path.as_deref())
    }
    /// A human handle: role, explicit name, profile, pet name, `kind-ordinal`,
    /// else kind.
    pub fn label(&self) -> String {
        if let Some(role) = self.role.as_deref().filter(|role| !role.is_empty()) {
            return role.to_owned();
        }
        if self.name_explicit
            && let Some(name) = self.name.as_deref().filter(|name| !name.is_empty())
        {
            return name.to_owned();
        }
        if let Some(profile) = self
            .profile
            .as_deref()
            .filter(|profile| !profile.is_empty())
        {
            return crate::config::display_profile_name(profile).to_owned();
        }
        if let Some(name) = self.name.as_deref().filter(|name| !name.is_empty()) {
            return name.to_owned();
        }
        match self.kind_ordinal {
            Some(ordinal) => format!("{}-{}", self.kind, ordinal),
            None => self.kind.to_string(),
        }
    }

    /// The pane's lane name, read as
    /// [`AgentState::lane_name`](crate::agents::AgentState::lane_name) reads it.
    pub fn lane_name(&self) -> Option<LaneName> {
        self.lane.as_ref().map(Lane::routing_name)
    }

    /// Whether the pane is in trunk's own lane, read as
    /// [`AgentState::in_trunk`](crate::agents::AgentState::in_trunk) reads it.
    pub fn in_trunk(&self) -> bool {
        self.lane.as_ref().is_some_and(Lane::is_trunk)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "row_kind", rename_all = "snake_case")]
pub enum RowCard {
    Agent(Arc<AgentCard>),
    Process(ProcessCard),
}

/// A background script as the card draws it: its one-line label, `script`
/// when it has no usable description, and when RimZ first saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardScript {
    pub label: String,
    pub started_at: Timestamp,
}

/// A field here carries what the renderer reads (a bool or a short label), not
/// the record behind it: the sidebar snapshot is persisted as `latest.json` and
/// projected for every pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentCard {
    pub status: AgentStatus,
    /// Projected `Failed` by the stall rung of `walk_rungs`; false for spent login (`Paused`),
    /// the stuck-stage overlay, and every earlier rung.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stalled: bool,
    /// The visible native or raised ask's summary; native asks omit it during automatic review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_detail: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub extra_questions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_tool: Option<crate::agent_activity::ToolUse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_asks: Vec<crate::agents::QueuedAsk>,
    /// Every armed one-shot delivery, soonest first, copied from the enriched rollup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_waits: Vec<PendingWait>,
    /// Open messages due for this card, copied from the enriched rollup.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub due_messages: usize,
    /// The pending `stop --when-idle` request, copied from the enriched rollup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_stop: Option<crate::agents::PendingIdleStop>,
    /// Background shells the session is running, copied from the rollup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_shells: Vec<BackgroundShell>,
    /// Scripts the session is running, oldest first, each as its label and
    /// first sighting; [`AgentCard::shown_scripts`] picks the ones drawn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_scripts: Vec<CardScript>,
    /// The running turn's shape, copied from the rollup: `reasoning` paints the
    /// thinking head, `acting` the working spinner, `parked` the secondary
    /// "background" marker.
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    pub task: Option<String>,
    /// The session's first usable user prompt, copied from `AgentState` as the
    /// stable unnamed-session label ahead of the latest prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    /// The session's latest user prompt, carried forward from `AgentState`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The parent's current user-authored turn boundary, copied from the rollup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_turn_started_at: Option<Timestamp>,
    /// Launch-seeded card label, shown until richer session naming arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Tier routing passed an earlier entry at launch ([`crate::agents::TierStamp::moved`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tier_moved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    /// The launch's configured native compaction count, before the provider's runtime cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<u64>,
    /// The agent's display handle — the team role it launched as (`planner`,
    /// `coder`), else its explicit name, else its profile (a workflow-embedded
    /// profile by its bare name), copied from the rollup. The card and
    /// notification labels render this in the provider brand color instead of
    /// the bare kind; `None` (a bare-kind launch) falls back to the kind. The
    /// kind stays on `SidebarRow::name` for brand lookup, spend attribution,
    /// and subagent nesting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hibernating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_error: Option<String>,
    /// The launch team copied from the rollup. Row sorting treats it as the
    /// cohort key ahead of `launch_group`; a finished pod receipt leads with
    /// the name when every stamped member shares it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Inline multi-agent launch cohort copied from the rollup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_group: Option<String>,
    /// Stable order inside the launch cohort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_ordinal: Option<u32>,
    #[serde(default, flatten)]
    pub usage: AgentUsageSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<AgentContext>,
    /// Cost of every pane-backed child this session launched, across all turns.
    /// The retained `sub_agents` list excludes reaped running ghosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_severity: Option<ContextSeverity>,
    /// The session's registration instant, copied from
    /// `AgentState.registered_at`. Dates first cost and newest-first groups,
    /// and seeds row ordering without an inherited shell slot, until a zone crossing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at: Option<Timestamp>,
    /// Latest launch or non-keepalive prompt, the group's quiet-clock input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engaged_at: Option<Timestamp>,
    /// How long this agent's *own* provider session has been quiet: the row
    /// clock as it stood before `fold_child_activity_onto_parents` raised it to
    /// a child's, set only on a row that fold actually raised. A delegating
    /// parent blocked on its children makes no model call for the whole wait,
    /// so this is the clock its prompt cache ages on. Read it through
    /// [`SidebarRow::own_last_activity`], never directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_last_activity: Option<Timestamp>,
    /// The per-agent cache clock the card's age pin reads: the resolved lifetime,
    /// fallback included, or the assumed ceiling ([`CacheClock::assumed`]) when no
    /// finite lifetime resolves. Enrichment stamps one on each agent's card, so
    /// only a card built without it lacks a clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheClock>,
    /// Current children and prior-turn finished children, nested under the parent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sub_agents: Vec<SidebarSubAgent>,
    /// The agent is condensing its context window right now.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    /// A compaction is awaiting a real reading on both the lifecycle and
    /// joined sidecar rails. The meter keeps its compaction glyph and hides stats.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacted_unmeasured: bool,
    /// The old prompt cache is irrelevant after compaction. Native turn starts
    /// use [`crate::agents::AgentState::compacted_since_prompt`]; other kinds
    /// use the resolved [`Self::compacted_unmeasured`]. The age pin and cache
    /// line stay hidden even while held warm; the stale-line age stays muted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacted_since_prompt: bool,
    /// Lifetime count of completed context compactions, copied from the rollup;
    /// the selected or held card's stats line (every engaged card under expanded
    /// density) renders `↻ N` from the first completed compaction.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub compaction_count: u32,
    /// Named tool calls observed for this session.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_calls: BTreeMap<String, u32>,
    /// Open run of consecutive identical tool calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_repeat: Option<crate::agent_activity::ToolRepeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<crate::agent_activity::ToolUse>,
    /// Label explaining why the row projected to paused or failed, or to waiting on a turn
    /// that sent no request to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_raised_at: Option<Timestamp>,
    /// Set by `project_display` when a current waiting subagent turned this
    /// parent card's displayed status to `waiting`; `None` for the parent's
    /// own wait or any other status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_wait: Option<crate::agents::DelegatedWait>,
    /// The room's loop bookings this card owns, in draw order with their bands. Beside
    /// `sub_agents` and `pending_waits` and in neither: no status, attention, count or
    /// sort reads them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookings: Vec<SidebarBooking>,
    /// The agents and teams this card launched directly, in launch order: no subagent, and
    /// no booked fire's launch. Beside `bookings` and as inert: no status, attention, count
    /// or sort reads them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launched: Vec<SidebarLaunched>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_end_reason: Option<crate::agents::SessionEndReason>,
    /// The agents this card's `Subagent` waits await that have no entry among its current
    /// children or its launched entries (a peer with its own card, a child from an earlier
    /// turn), in wait order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub awaited: Vec<SidebarAwaitedAgent>,
}

/// One agent a card waits on outside its subagents list, with what its waits entry
/// draws, joined from the fold's rows after aggregation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarAwaitedAgent {
    /// The awaited row's display status; `None` when no row answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AgentStatus>,
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    /// The awaited row is condensing its context window; false when no row answers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    /// The awaited row's pane; `None` when no row answers or it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<PaneId>,
    /// The run start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    /// The run's terminal status while it still owes its report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<String>,
    /// The awaited record's launch profile; `None` when no record answers or it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The awaited record's lane when it carries an explicit name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// The awaited card's activity text alone, never its error or wait sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// How long a card's prompt cache stays warm: either the resolved agent lifetime
/// (`assumed == false`, plus the finite maximum while keep-warm holds, which a stage
/// condition can release early) or a display-only assumed expiry ceiling when the
/// agent has no resolved lifetime (`assumed == true`), paired with the last request
/// (`AgentState::last_request_at`, pings included).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CacheClock {
    pub ceiling_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_until: Option<Timestamp>,
    /// Producer-priced cache write of the card's current context at its observed write tier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewarm_cost_usd: Option<f64>,
    /// `last_request_at` is the provider's own record of the request
    /// ([`AgentState::last_request_recorded`](crate::agents::AgentState::last_request_recorded)),
    /// not the hook estimate: the card may count its last minute down in seconds.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recorded: bool,
    /// `ceiling_secs` is an assumed expiry horizon guessed for an agent with no
    /// resolved prompt-cache lifetime. Display-only: only the sidebar card
    /// renderer may read it; automation reads
    /// [`HarnessConfig::prompt_cache_lifetime`](crate::config::HarnessConfig::prompt_cache_lifetime).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub assumed: bool,
}

impl Default for AgentCard {
    fn default() -> Self {
        Self {
            status: AgentStatus::Idle,
            stalled: false,
            ask_detail: None,
            extra_questions: 0,
            permission_tool: None,
            plan_excerpt: None,
            queued_asks: Vec::new(),
            pending_waits: Vec::new(),
            due_messages: 0,
            idle_stop: None,
            background_shells: Vec::new(),
            background_scripts: Vec::new(),
            phase: TurnPhase::Idle,
            task: None,
            first_prompt: None,
            prompt: None,
            user_turn_started_at: None,
            description: None,
            model: None,
            tier_moved: false,
            effort: None,
            fast: false,
            auto_compact: None,
            handle: None,
            hibernating: false,
            wake_error: None,
            team: None,
            launch_group: None,
            launch_ordinal: None,
            usage: AgentUsageSummary::default(),
            context: None,
            delegated_cost_usd: None,
            context_severity: None,
            registered_at: None,
            engaged_at: None,
            own_last_activity: None,
            cache: None,
            sub_agents: Vec::new(),
            compacting: false,
            compacted_unmeasured: false,
            compacted_since_prompt: false,
            compaction_count: 0,
            tool_calls: BTreeMap::new(),
            tool_repeat: None,
            current_tool: None,
            turn_error_label: None,
            overlay_raised_at: None,
            delegated_wait: None,
            bookings: Vec::new(),
            launched: Vec::new(),
            predecessor_end_reason: None,
            awaited: Vec::new(),
        }
    }
}

/// One launch the room's loop is booked to start, or started, for the card it sits on:
/// a staying one-off loop task an agent booked (`rimz loop add` from its pane). It reads
/// no harness type, so the renderer draws it without adding a rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarBooking {
    /// The loop task's name.
    pub task: String,
    pub starts: BookingStarts,
    pub band: BookingBand,
    /// The loop's own reason the task needs a fix (`TaskReading::attention`); set
    /// exactly when the band is [`BookingBand::NeedsFix`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_fix: Option<String>,
    pub state: BookingState,
    /// The lane the entry names: a team's as its target types it, a fired agent's named lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// The booking's own text: its label, else its launch `--description`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The recorded verdict of a closed launched entry: `Success` for a solo agent's
/// success (or idle kept verdict) or a team whose board read `Done`, `Failed` for a
/// solo agent's failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchedVerdict {
    Success,
    Failed,
}

/// One launch the card's agent made directly, for the card it sits on: a solo peer, or every
/// seat of a team. It reads no harness type, so the renderer draws it without adding a rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarLaunched {
    pub starts: BookingStarts,
    /// Provider kind of a solo launch; absent for a team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AgentKind>,
    /// A team's lane other than trunk's, else the peer's named lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    /// A solo peer's launch description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The launch ids of its rows.
    pub launches: Vec<String>,
    /// Its first registration.
    pub at: Timestamp,
    /// What the launch has alive in this fold; `None` once nothing is: the entry is
    /// finished unless it is `starting`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<BookingLive>,
    /// The launch lane read a row of it alive with no row yet begun, its row is still in the
    /// fold, and no card holds it yet: the entry is in flight and reads `starting`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starting: bool,
    /// When the entry finished: the latest rest instant of its rows (with its board at
    /// `Done` for a team), or its end when it closed without resting, pane open or closed;
    /// `None` while working or starting, or when closed with no published finish yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// Finished before the launching card's latest user turn (`user_turn_started_at`).
    /// Always `false` when `finished_at` is `None` (working, starting, or closed without a
    /// published finish yet) or when the launcher has no turn start.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prior_turn: bool,
    /// A closed entry's recorded verdict; `None` while live or starting, or when its launch
    /// holder holds neither success nor failure (or a closed team's board is not `Done`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<LaunchedVerdict>,
    /// The session id `rimz agents resume` reopens; present exactly when the entry is a
    /// closed, resumable solo agent whose recorded working directory existed when the
    /// launched lane last read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen_session: Option<AgentSessionId>,
    /// The pull request of the branch its tree runs on.
    pub pr: BookingPr,
    /// A team entry's cohort, the instance a `Team` wait on it names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::ids::TeamInstanceId>,
}

impl SidebarLaunched {
    /// Finished once nothing it launched is alive (and it is not starting), or once
    /// everything alive of it is at rest (carrying its rest instant in `finished_at`).
    pub fn is_finished(&self) -> bool {
        (self.live.is_none() && !self.starting) || self.finished_at.is_some()
    }

    /// The pane a click on the entry focuses: its live launch's.
    pub fn live_pane(&self) -> Option<&PaneId> {
        self.live.as_ref().and_then(|live| live.pane.as_ref())
    }
}

/// What a booking launches: a configured team, or an agent profile or kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum BookingStarts {
    Team(String),
    Profile(String),
}

/// Where an entry stands in the card's list, which arrives in draw order: every
/// `NeedsFix` first, then `Fired` and `Next`. An adopted entry (one its booker, now
/// ended, left to this card) of band `Fired` or `Next` follows the fired entry whose
/// launch booked it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookingBand {
    NeedsFix,
    Fired,
    Next,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BookingState {
    Waiting(BookingWait),
    Fired(BookingFire),
}

/// A booking before its fire.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingWait {
    /// What keeps a condition trigger from firing; `None` for any other trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<BookingBlocker>,
    /// A trigger that is no condition, in the loop's own words (`once at 2026-11-14 03:00`,
    /// ``cron `*/30 * * * *` ``).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<String>,
    /// Every unmet term joins a sibling on the card that has not fired: the entry fires
    /// after it, so it is not the next to fire.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_unfired: bool,
}

/// The blocking term of a waiting condition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingBlocker {
    /// The sibling booking on this card whose destination branch the term reads; the
    /// line then reads `after <task>` in place of the raw term.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<BookingSibling>,
    /// The raw term key, such as `pr[feature]`.
    pub key: String,
    /// The term's reading; `None` while it is unread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<String>,
    /// The cached pull request number behind a forge key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    /// How many further terms are unmet (` +N`).
    #[serde(default)]
    pub more: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingSibling {
    pub state: SiblingState,
    /// What the sibling starts and the lane its entry names: the words its own entry is
    /// drawn with.
    pub starts: BookingStarts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiblingState {
    Waiting,
    /// Fired with nothing launched yet and no end: its agent step has not started.
    Starting,
    /// Fired with something it launched alive.
    Running,
    /// Fired with nothing it launched alive.
    Ended,
}

/// A booking after its fire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingFire {
    /// The launch ledger's fire time.
    pub at: Timestamp,
    /// What the launch has alive in this fold; `None` once nothing is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<BookingLive>,
    /// The latest end stamp the room's records hold for the launch, else, once its rows
    /// are pruned, the one last published; read only when `live` is `None`, and `None`
    /// there means the line reads `ended`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    /// Fired, nothing it launched has a row yet, no bookings pass recorded a launch of its
    /// rows, and the room's records hold no end for the launch: the line reads `starting`,
    /// and the entry is neither ended nor older.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starting: bool,
    /// The pull request of the launch's own destination branch.
    pub pr: BookingPr,
    /// The stage is finished (D11): its pull request merged, or no waiting entry on
    /// the card depends on it and either its team's board reached `Done` (with its
    /// panes open or closed) or it ended with no worktree at all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub finished: bool,
    /// A waiting entry on the card has an unmet term joined to this one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub depended_on: bool,
}

/// The live side of a fired booking: its lead's display status, and the pane a click
/// focuses (the launched agent's, or the one `rimz teams focus` picks for a team).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingLive {
    /// A team's status is its members' most urgent: waiting, then failed, then
    /// running; else the leader's.
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    /// A team's board stage, from the pipeline attached to its group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<BookingStage>,
    /// An agent lead's activity text, as its own card shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `None` when the focus row is hidden or has no pane: a click then selects the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<PaneId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingStage {
    pub stage: String,
    /// The board reached `Done`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

/// The own-branch pull request reading: `None` is a probe that found no pull request,
/// `Unread` a branch no probe has read (or a launch with no branch).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "pr", rename_all = "snake_case")]
pub enum BookingPr {
    #[default]
    Unread,
    None,
    Open {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<u64>,
    },
    Merged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<u64>,
    },
    Closed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<u64>,
    },
}

impl SidebarBooking {
    fn fire(&self) -> Option<&BookingFire> {
        match &self.state {
            BookingState::Fired(fire) => Some(fire),
            BookingState::Waiting(_) => None,
        }
    }

    /// Fired, something it launched alive, and not finished: the `N running` count.
    pub fn is_running(&self) -> bool {
        self.fire()
            .is_some_and(|fire| fire.live.is_some() && !fire.finished)
    }

    /// Fired, nothing alive, and a probe proved no pull request: `ended, no PR`.
    pub fn ended_without_pr(&self) -> bool {
        self.fire()
            .is_some_and(|fire| fire.live.is_none() && !fire.starting && fire.pr == BookingPr::None)
    }

    pub fn is_finished(&self) -> bool {
        self.fire().is_some_and(|fire| fire.finished)
    }

    /// The pane a click on a fired entry focuses: its live launch's.
    pub fn live_pane(&self) -> Option<&PaneId> {
        self.fire()
            .and_then(|fire| fire.live.as_ref())
            .and_then(|live| live.pane.as_ref())
    }
}

/// The card's one-line description, with its presentation role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardDescription {
    Error(String),
    Retrying(String),
    Wait(String),
    Activity(String),
    PredecessorEnded(String),
    None,
}

impl AgentCard {
    /// Project the base card before pane, child, and display-status enrichment.
    pub fn from_agent(agent: &crate::agents::AgentState, now: Timestamp) -> Self {
        let (status, phase, ask) = if agent.is_reviewing_permission(now) {
            (AgentStatus::Running, TurnPhase::Reasoning, None)
        } else if agent.is_awaiting_input() {
            (
                AgentStatus::Waiting,
                TurnPhase::Idle,
                agent.open_ask.as_ref(),
            )
        } else {
            (agent.status, agent.phase, None)
        };
        let ask_detail = ask
            .and_then(|ask| ask.detail.as_deref())
            .and_then(crate::agents::single_line_description);
        let permission_tool = ask
            .filter(|ask| ask.kind == crate::agents::AskKind::Permission)
            .and_then(|ask| ask.permission_tool.clone());
        let plan_excerpt = ask
            .filter(|ask| ask.kind == crate::agents::AskKind::PlanApproval)
            .and_then(|ask| ask.plan_excerpt.clone());
        let extra_questions = ask
            .filter(|_| ask_detail.is_some() || permission_tool.is_some() || plan_excerpt.is_some())
            .map_or(0, |ask| ask.extra_questions);
        let compacted_unmeasured = agent.compacted_unmeasured
            && !agent
                .joined_context_reading()
                .is_some_and(|reading| reading.is_sidecar() && reading.is_measured());
        let (context, usage) = agent.projected_context_and_usage();
        Self {
            status,
            stalled: false,
            ask_detail,
            extra_questions,
            permission_tool,
            plan_excerpt,
            queued_asks: agent.queued_asks.clone(),
            pending_waits: agent.pending_waits.clone(),
            due_messages: agent.due_messages,
            idle_stop: agent.idle_stop.clone(),
            background_shells: agent.background_shells.clone(),
            background_scripts: agent
                .background_scripts
                .iter()
                .filter(|script| {
                    ask.and_then(|ask| ask.native_key.as_ref())
                        .is_none_or(|key| script.held_by.as_ref() != Some(key))
                })
                .map(|script| CardScript {
                    label: script
                        .description
                        .as_deref()
                        .filter(|value| crate::agents::usable_description(value))
                        .and_then(crate::agents::single_line_description)
                        .unwrap_or_else(|| "script".to_owned()),
                    started_at: script.started_at,
                })
                .collect(),
            phase,
            task: agent.task.clone(),
            first_prompt: agent.first_prompt.clone(),
            prompt: agent.prompt.clone(),
            user_turn_started_at: agent.user_turn_started_at,
            description: agent.description.clone(),
            model: agent.model.clone(),
            tier_moved: agent.tier.as_ref().is_some_and(|tier| tier.moved()),
            effort: agent.effort.clone(),
            fast: agent.fast_mode(),
            auto_compact: agent.record.as_ref().and_then(|record| record.auto_compact),
            handle: crate::agents::pane_title::card_handle(
                agent.role.as_deref(),
                agent.name.as_deref(),
                agent.name_explicit,
                agent.profile.as_deref(),
            ),
            hibernating: agent.hibernation.is_some() && !agent.hibernation_transition,
            wake_error: agent
                .hibernation
                .as_ref()
                .filter(|_| !agent.hibernation_transition)
                .and_then(|hibernation| hibernation.wake_error.as_deref())
                .and_then(crate::agents::single_line_description),
            team: agent.team.clone(),
            launch_group: agent.launch_group.clone(),
            launch_ordinal: agent.launch_ordinal,
            usage,
            context,
            delegated_cost_usd: None,
            context_severity: None,
            registered_at: agent.registered_at,
            engaged_at: agent.registered_at.max(agent.last_prompt_at),
            own_last_activity: None,
            cache: None,
            sub_agents: Vec::new(),
            compacting: agent.is_compacting(now),
            compacted_unmeasured,
            compacted_since_prompt: if agent.has_native_turn_started() {
                agent.compacted_since_prompt()
            } else {
                compacted_unmeasured
            },
            compaction_count: agent.compaction_count,
            tool_calls: agent.tool_calls.clone(),
            tool_repeat: agent.tool_repeat.clone(),
            current_tool: agent.current_tool.clone(),
            turn_error_label: None,
            overlay_raised_at: None,
            delegated_wait: None,
            bookings: Vec::new(),
            launched: Vec::new(),
            predecessor_end_reason: agent.predecessor_end_reason,
            awaited: Vec::new(),
        }
    }

    /// The scripts that count as background work at the view's clock: those
    /// running at least [`crate::agents::BACKGROUND_SCRIPT_SHOWN_AFTER`].
    pub fn shown_scripts(&self, now: Timestamp) -> impl Iterator<Item = &CardScript> {
        self.background_scripts.iter().filter(move |script| {
            now.duration_since(script.started_at) >= crate::agents::BACKGROUND_SCRIPT_SHOWN_AFTER
        })
    }

    /// The blocking ask's summary while the card is waiting on its own ask.
    pub fn open_ask(&self) -> Option<&str> {
        if self.status != AgentStatus::Waiting || self.delegated_wait.is_some() {
            return None;
        }
        self.ask_detail.as_deref()
    }

    pub fn permission_tool(&self) -> Option<&crate::agent_activity::ToolUse> {
        if self.status != AgentStatus::Waiting || self.delegated_wait.is_some() {
            return None;
        }
        self.permission_tool.as_ref()
    }

    pub fn plan_excerpt(&self) -> Option<&str> {
        if self.status != AgentStatus::Waiting || self.delegated_wait.is_some() {
            return None;
        }
        self.plan_excerpt.as_deref()
    }

    pub(crate) fn queued_question(&self) -> Option<&crate::agents::QueuedAsk> {
        self.queued_asks
            .first()
            .filter(|_| matches!(self.status, AgentStatus::Running | AgentStatus::Waiting))
    }

    pub fn current_tool(&self) -> Option<&crate::agent_activity::ToolUse> {
        self.current_tool.as_ref().filter(|_| {
            self.status == AgentStatus::Running
                && !self.stalled
                && !self.compacting
                && self.phase != TurnPhase::Parked
                && self.delegated_wait.is_none()
                && self.open_ask().is_none()
        })
    }

    pub(crate) fn live_permission_mode(&self) -> Option<crate::agents::LivePermissionMode> {
        self.context
            .as_ref()
            .and_then(|context| context.permission_mode)
    }

    pub(crate) fn predecessor_end_reason(&self) -> Option<crate::agents::SessionEndReason> {
        self.predecessor_end_reason
            .filter(|reason| reason.successor_label().is_some())
    }

    pub(crate) fn request_retry(&self) -> Option<crate::agents::RequestRetry> {
        (self.status == AgentStatus::Running
            && self.delegated_wait.is_none()
            && self
                .turn_error_label
                .as_deref()
                .and_then(crate::agents::single_line_description)
                .is_none())
        .then(|| {
            self.context
                .as_ref()
                .and_then(|context| context.request_retry)
        })
        .flatten()
    }

    /// Waiting-subagent label, error reason, request retry, a resting turn's wait, activity,
    /// or no description, at the view's clock.
    pub fn description(&self, now: Timestamp) -> CardDescription {
        if let Some(wait) = &self.delegated_wait {
            return CardDescription::Error(wait.label());
        }
        if let Some(label) = self
            .turn_error_label
            .as_deref()
            .and_then(crate::agents::single_line_description)
        {
            return CardDescription::Error(label);
        }
        if let Some(retry) = self.request_retry() {
            return CardDescription::Retrying(retry.label());
        }
        let wait_class = match self.status {
            AgentStatus::Running if matches!(self.phase, TurnPhase::Idle | TurnPhase::Parked) => {
                Some(PendingWaitClass::Working)
            }
            AgentStatus::Sleeping => Some(PendingWaitClass::Sleeping),
            _ => None,
        };
        if let Some(wait) = self
            .pending_waits
            .iter()
            .find(|wait| Some(wait.class) == wait_class)
        {
            return CardDescription::Wait(wait.label(now));
        }
        if wait_class == Some(PendingWaitClass::Working)
            && let Some(script) = self.shown_scripts(now).next()
        {
            return CardDescription::Wait(format!("wakes after {}", script.label));
        }
        if let Some(text) = self
            .activity_description()
            .and_then(crate::agents::single_line_description)
        {
            return CardDescription::Activity(text);
        }
        if let Some(label) = self
            .predecessor_end_reason()
            .and_then(crate::agents::SessionEndReason::successor_label)
        {
            return CardDescription::PredecessorEnded(label.to_owned());
        }
        CardDescription::None
    }

    pub fn current_sub_agents(&self) -> impl Iterator<Item = &SidebarSubAgent> {
        self.sub_agents.iter().filter(|child| !child.prior_turn)
    }

    /// Session cost plus the cost of pane-backed children this session launched.
    pub fn cost_usd(&self) -> Option<f64> {
        crate::agents::spending::sum_optional_cost(
            self.context
                .as_ref()
                .and_then(|context| context.cost.as_ref())
                .and_then(|cost| cost.total_cost_usd),
            self.delegated_cost_usd,
        )
    }

    /// One-line activity label for CLI and sidebar rows: a rich session name
    /// that does not merely prefix the prompt, rich session preview, launch
    /// description, live task, first prompt, then latest prompt.
    pub fn activity_description(&self) -> Option<&str> {
        select_activity_description(
            self.context.as_ref(),
            self.description.as_deref(),
            self.task.as_deref(),
            self.first_prompt.as_deref(),
            self.prompt.as_deref(),
        )
    }

    pub(crate) fn context_reading(&self) -> Option<JoinedContextReading> {
        join_context_readings(
            self.context.as_ref(),
            &self.usage,
            RetiredReadings::default(),
            self.compacted_unmeasured,
        )
    }

    pub fn context_window(&self) -> Option<u64> {
        self.context
            .as_ref()
            .and_then(|context| context.tokens.as_ref())
            .and_then(|tokens| tokens.context_window_size)
            .filter(|window| *window > 0)
            .or_else(|| self.usage.context_window.filter(|window| *window > 0))
    }

    pub(super) fn context_fill_with_default(
        &self,
        default_window: Option<u64>,
    ) -> Option<ContextFill> {
        let reading = self.context_reading()?;
        let sidecar_window = self
            .context
            .as_ref()
            .and_then(|context| context.tokens.as_ref())
            .and_then(|tokens| tokens.context_window_size);
        ContextFill::from_joined(
            reading,
            sidecar_window,
            self.usage.context_window,
            default_window,
        )
    }

    pub fn context_fill(&self) -> Option<ContextFill> {
        self.context_fill_with_default(None)
    }

    pub fn call_split(&self) -> Option<RowCallSplit> {
        self.context_reading()
            .and_then(JoinedContextReading::call)
            .map(RowCallSplit::from)
    }

    pub fn has_session_history(&self) -> bool {
        self.usage
            .reading()
            .is_some_and(crate::agents::context::reading::ContextReading::is_nonzero)
            || self.usage.run_total_tokens.is_some_and(|total| total > 0)
            || self.compaction_count > 0
            || self.compacted_unmeasured
            || !self.tool_calls.is_empty()
            || self.context_fill().is_some_and(ContextFill::is_nonzero)
            || self
                .context
                .as_ref()
                .and_then(|context| context.tokens.as_ref())
                .and_then(|tokens| tokens.session_usage.as_ref())
                .is_some_and(|usage| !usage.is_zero())
            || self
                .context
                .as_ref()
                .and_then(|context| context.cost.as_ref())
                .and_then(|cost| cost.total_cost_usd)
                .is_some_and(|cost| cost > 0.0)
            || self.delegated_cost_usd.is_some_and(|cost| cost > 0.0)
    }

    fn context_meter_with(
        &self,
        limits: crate::agents::context::ResolvedContextLimits,
        scale: ContextMeterScale,
    ) -> ContextMeterReading {
        let capacity = limits
            .compaction
            .map(|compaction| compaction.capacity)
            .or(limits.window);
        let target = limits
            .compaction
            .filter(|_| scale == ContextMeterScale::Compaction)
            .map(|compaction| compaction.point);
        let fill = self.context_fill_with_default(limits.default_window);
        let (compact_at, fill) = match (target, fill) {
            (Some(point), Some(fill)) => match fill.rebased(point) {
                Some(rebased) => (Some(point), Some(rebased)),
                None => (None, Some(fill)),
            },
            (target, fill) => (target, fill),
        };
        ContextMeterReading {
            window: limits.window,
            capacity,
            compact_at,
            percent: fill.and_then(ContextFill::display_percent),
            precise_percent: fill.and_then(ContextFill::precise_percent),
            estimated_percent: fill.and_then(ContextFill::estimated_percent),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessState {
    #[default]
    Idle,
    Busy,
    Stuck,
}

impl ProcessState {
    pub fn is_idle(&self) -> bool {
        *self == Self::Idle
    }

    pub fn is_busy(&self) -> bool {
        *self == Self::Busy
    }

    pub(super) fn status_head(self) -> crate::config::AnimationRole {
        match self {
            Self::Busy => crate::config::AnimationRole::Working,
            Self::Stuck => crate::config::AnimationRole::Failed,
            Self::Idle => crate::config::AnimationRole::Idle,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProcessCard {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_tracked: Option<crate::agents::NotTracked>,
    #[serde(default, skip_serializing_if = "ProcessState::is_idle")]
    pub state: ProcessState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rss_kb: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pct: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_bps: Option<u64>,
}

/// The latest call's token composition, from the rich per-call blob or the
/// lifecycle rail ([`AgentCard::call_split`]); the renderer legends it and
/// segments the context bar by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowCallSplit {
    /// Tokens read back from cache (`◌`).
    pub cache_read: u64,
    /// Tokens newly written into cache (`◍`).
    pub cache_write: u64,
    /// Fresh, uncached input (`↘`).
    pub fresh_input: u64,
    /// Output generated (`↗`) — it joins the window next turn.
    pub output: u64,
}

impl From<CallSplit> for RowCallSplit {
    fn from(split: CallSplit) -> Self {
        Self {
            cache_read: split.cache_read(),
            cache_write: split.cache_write(),
            fresh_input: split.fresh_input(),
            output: split.output(),
        }
    }
}

impl RowCallSplit {
    /// The window numerator — everything occupying the window after this call.
    pub fn filled(&self) -> u64 {
        self.cache_read + self.cache_write + self.fresh_input
    }
}

/// `skip_serializing_if` helper: the resting phase is the default and stays off
/// the wire.
fn turn_phase_is_idle(phase: &TurnPhase) -> bool {
    *phase == TurnPhase::Idle
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// The child's token figure, typed by what it measures so the glyph follows the
/// meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentTokens {
    Window(u64),
    /// Tokens the child consumed over its whole run; painted with the total
    /// glyph.
    Total(u64),
}

/// A compact summary of a child agent, nested under its parent's row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarSubAgent {
    pub id: String,
    pub kind: AgentKind,
    /// The child's live pane while it is bound in this frame; absent for provider-native children.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<PaneId>,
    /// Finished child from before the parent's current user-authored turn; never `Running`.
    #[serde(default)]
    pub prior_turn: bool,
    /// Whether this entry can be reopened through `rimz agents resume`: true
    /// for a launched child whose recorded session can resume
    /// ([`crate::agents::AgentState::resumable`]), false for provider-native
    /// entries and every other launched child.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reopenable: bool,
    /// The subagent's type (`Explore`, `review`, …). A launched child's type is
    /// its launch profile, or its agent kind for a bare-kind launch, never its
    /// petname. A provider-native child falls back to a short degraded id when
    /// no type was reported.
    pub name: String,
    /// Minted address name for a pane-backed launched child. Provider-native
    /// children have no address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub petname: Option<String>,
    /// Whether this is a provider-native paneless child. The neutral marker
    /// survives publication so consumers can lift the child's attention state.
    #[serde(default, skip_serializing_if = "is_false")]
    pub provider_native: bool,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<crate::agents::SubagentOutcome>,
    /// An open native or launched child projected failed for silence, not a finished run.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stalled: bool,
    /// The child is compacting, or a compaction continue is still owed to it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub compacting: bool,
    /// The displayed turn's shape: reasoning or acting while running, or
    /// `parked` when pending background work outlived a clean turn end.
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    /// Raw displayed error label; collapsed to one line by the renderer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    /// The `subagents/` profile a pane-backed child launched as;
    /// absent for provider-native children and bare-kind launches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The child's lane when it carries an explicit name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A launched child's own fast-mode reading; always false for provider-native children.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Window occupancy when known, otherwise a provider-reported whole-run total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<SubAgentTokens>,
    /// The child's reported context window size, the denominator for its
    /// `Window` tokens; absent when the child reported none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Completed compactions in the child's own context.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub compaction_count: u32,
    /// Exact cumulative cost from a provider-native child feed, or from a
    /// pane-backed child's own session sidecar. Provider-native cost is already
    /// included in the parent transcript; pane-backed cost is added separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// When the child entered rest, used by the round rule and, without a finish stamp, by
    /// the delegation paging's newest-finish-first order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rested_at: Option<Timestamp>,
    pub last_activity: Timestamp,
    /// When quietness began when later than `last_activity` (a recorded
    /// open-turn request or a hookless wait release). Absent otherwise; read
    /// through [`Self::effective_quiet_since`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_since: Option<Timestamp>,
    /// The child's registration instant, copied from `AgentState.registered_at`.
    /// This is the spawn-order sort key: present from first observation and
    /// stable across refreshes, unlike the enrichment-fed `started_at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at: Option<Timestamp>,
}

impl SidebarSubAgent {
    pub fn holds_parent_turn(&self) -> bool {
        self.status == AgentStatus::Running
    }

    /// The instant this child's quiet clock counts from, matching
    /// `AgentState::quiet_since`.
    pub fn effective_quiet_since(&self) -> Timestamp {
        self.quiet_since
            .map_or(self.last_activity, |at| at.max(self.last_activity))
    }

    pub(crate) fn context_fill(&self) -> Option<ContextFill> {
        let SubAgentTokens::Window(used) = self.tokens? else {
            return None;
        };
        Some(ContextFill::from_tokens(used, self.context_window))
    }

    pub(crate) fn display_model(&self) -> Option<crate::agents::model_display::RenderedModel> {
        let model = self.model.as_deref()?;
        Some(crate::agents::model_display::RenderedModel::for_kind(
            model,
            self.kind.as_str(),
        ))
    }

    pub(crate) fn display_effort(&self) -> Option<&str> {
        self.effort.as_deref().filter(|effort| !effort.is_empty())
    }

    pub fn reported_outcome(&self) -> Option<crate::agents::SubagentOutcome> {
        self.outcome
    }

    pub fn value_state(&self, value: crate::agents::SubAgentValue) -> crate::agents::ValueState {
        let reported = match value {
            crate::agents::SubAgentValue::Model => {
                self.model.as_deref().is_some_and(|model| !model.is_empty())
            }
            crate::agents::SubAgentValue::Effort => self.display_effort().is_some(),
            crate::agents::SubAgentValue::Tokens => self.tokens.is_some(),
            crate::agents::SubAgentValue::Cost => self.cost_usd.is_some(),
            crate::agents::SubAgentValue::Outcome => self.reported_outcome().is_some(),
        };
        crate::agents::value_state_for_kind(
            self.kind.as_str(),
            crate::agents::ValueClass::SubAgent(value),
            reported,
        )
    }
}

#[cfg(test)]
mod tests;
