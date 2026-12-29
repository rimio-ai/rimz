use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[cfg(test)]
use crate::agents::context::reading::CallSplit;
use crate::agents::context::reading::{
    ContextFill, JoinedContextReading, RetiredReadings, join_context_readings,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarRow {
    pub id: String,
    pub name: String,
    pub pane: Option<PaneRef>,
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<Lane>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inactive: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub attention_score: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_at_ms: Option<i64>,
    pub last_activity: Timestamp,
    #[serde(flatten)]
    pub card: RowCard,
}

impl SidebarRow {
    pub(crate) fn session_key(&self) -> (AgentKind, AgentSessionId) {
        (
            AgentKind::new_unchecked(self.name.clone()),
            AgentSessionId::from(self.id.as_str()),
        )
    }

    pub fn lane_path(&self) -> Option<&str> {
        self.checkout.as_deref().or(self.worktree_path.as_deref())
    }
    pub(crate) fn pane_ids(&self) -> impl Iterator<Item = &PaneId> {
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

    pub(crate) fn as_process_mut(&mut self) -> Option<&mut ProcessCard> {
        match &mut self.card {
            RowCard::Agent(_) => None,
            RowCard::Process(card) => Some(card),
        }
    }

    pub(crate) fn launch_cohort(&self) -> Option<&str> {
        let agent = self.as_agent()?;
        agent.team.as_deref().or(agent.launch_group.as_deref())
    }

    pub(crate) fn team(&self) -> Option<&str> {
        self.as_agent()?.team.as_deref()
    }

    pub fn display_name(&self) -> &str {
        self.as_agent()
            .and_then(|card| card.handle.as_deref())
            .unwrap_or(&self.name)
    }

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

    pub(crate) fn own_last_activity(&self) -> Timestamp {
        self.as_agent()
            .and_then(|agent| agent.own_last_activity)
            .unwrap_or(self.last_activity)
    }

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

    pub fn attention_pane(&self) -> Option<&PaneId> {
        if let Some(pane) = self.delegated_wait().and_then(|wait| wait.pane.as_ref()) {
            return Some(pane);
        }
        self.pane.as_ref().map(|pane| &pane.pane_id)
    }

    pub(crate) fn phase(&self) -> TurnPhase {
        self.as_agent().map_or(TurnPhase::Idle, |agent| agent.phase)
    }

    pub fn task(&self) -> Option<&str> {
        self.as_agent().and_then(|agent| agent.task.as_deref())
    }

    pub(crate) fn model(&self) -> Option<&str> {
        self.as_agent().and_then(|agent| agent.model.as_deref())
    }

    pub fn turn_error_label(&self) -> Option<&str> {
        self.as_agent()
            .and_then(|agent| agent.turn_error_label.as_deref())
    }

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

    pub(crate) fn process_is_busy(&self) -> bool {
        self.as_process()
            .is_some_and(|process| process.state == ProcessState::Busy)
    }

    #[cfg(test)]
    pub(crate) fn context_window(&self) -> Option<u64> {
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

    fn has_empty_context_meter(&self, scale: ContextMeterScale) -> bool {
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub name_explicit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_lane: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<Lane>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentSessionId>,
    pub pane_id: PaneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
}

impl PaneAgent {
    pub(crate) fn label(&self) -> String {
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

    pub(crate) fn lane_name(&self) -> Option<LaneName> {
        self.lane.as_ref().map(Lane::routing_name)
    }

    pub(crate) fn in_trunk(&self) -> bool {
        self.lane.as_ref().is_some_and(Lane::is_trunk)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "row_kind", rename_all = "snake_case")]
pub enum RowCard {
    Agent(Arc<AgentCard>),
    Process(ProcessCard),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardScript {
    pub label: String,
    pub started_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentCard {
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stalled: bool,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_waits: Vec<PendingWait>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub due_messages: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_stop: Option<crate::agents::PendingIdleStop>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_shells: Vec<BackgroundShell>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_scripts: Vec<CardScript>,
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_turn_started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tier_moved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub yolo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hibernating: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_ordinal: Option<u32>,
    #[serde(default, flatten)]
    pub usage: AgentUsageSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<AgentContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_severity: Option<ContextSeverity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engaged_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_last_activity: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<CacheClock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sub_agents: Vec<SidebarSubAgent>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacted_unmeasured: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacted_since_prompt: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub compaction_count: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_calls: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_repeat: Option<crate::agent_activity::ToolRepeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<crate::agent_activity::ToolUse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_raised_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_wait: Option<crate::agents::DelegatedWait>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bookings: Vec<SidebarBooking>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launched: Vec<SidebarLaunched>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_end_reason: Option<crate::agents::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub awaited: Vec<SidebarAwaitedAgent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarAwaitedAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AgentStatus>,
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<PaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CacheClock {
    pub ceiling_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_until: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewarm_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recorded: bool,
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
            yolo: false,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarBooking {
    pub task: String,
    pub starts: BookingStarts,
    pub band: BookingBand,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_fix: Option<String>,
    pub state: BookingState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchedVerdict {
    Success,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarLaunched {
    pub starts: BookingStarts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub launches: Vec<String>,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<BookingLive>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prior_turn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<LaunchedVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen_session: Option<AgentSessionId>,
    pub pr: BookingPr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::ids::TeamInstanceId>,
}

impl SidebarLaunched {
    pub(crate) fn is_finished(&self) -> bool {
        (self.live.is_none() && !self.starting) || self.finished_at.is_some()
    }

    pub(crate) fn live_pane(&self) -> Option<&PaneId> {
        self.live.as_ref().and_then(|live| live.pane.as_ref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum BookingStarts {
    Team(String),
    Profile(String),
}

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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingWait {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<BookingBlocker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_unfired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingBlocker {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<BookingSibling>,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    #[serde(default)]
    pub more: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingSibling {
    pub state: SiblingState,
    pub starts: BookingStarts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiblingState {
    Waiting,
    Starting,
    Running,
    Ended,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingFire {
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<BookingLive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub starting: bool,
    pub pr: BookingPr,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub finished: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub depended_on: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingLive {
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<BookingStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<PaneId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookingStage {
    pub stage: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
}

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

    pub(crate) fn is_running(&self) -> bool {
        self.fire()
            .is_some_and(|fire| fire.live.is_some() && !fire.finished)
    }

    pub(crate) fn ended_without_pr(&self) -> bool {
        self.fire()
            .is_some_and(|fire| fire.live.is_none() && !fire.starting && fire.pr == BookingPr::None)
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.fire().is_some_and(|fire| fire.finished)
    }

    pub(crate) fn live_pane(&self) -> Option<&PaneId> {
        self.fire()
            .and_then(|fire| fire.live.as_ref())
            .and_then(|live| live.pane.as_ref())
    }
}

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
    pub(crate) fn from_agent(agent: &crate::agents::AgentState, now: Timestamp) -> Self {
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
            yolo: agent.mode.is_some_and(|mode| {
                crate::agents::definition::LaunchPermissionArgs::of_kind(&agent.kind)
                    .transport_mode(mode)
                    == crate::agents::PermissionMode::Yolo
            }),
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

    pub(crate) fn shown_scripts(&self, now: Timestamp) -> impl Iterator<Item = &CardScript> {
        self.background_scripts.iter().filter(move |script| {
            now.duration_since(script.started_at) >= crate::agents::BACKGROUND_SCRIPT_SHOWN_AFTER
        })
    }

    fn waiting_on_own_ask(&self) -> bool {
        self.status == AgentStatus::Waiting && self.delegated_wait.is_none()
    }

    pub fn open_ask(&self) -> Option<&str> {
        self.ask_detail
            .as_deref()
            .filter(|_| self.waiting_on_own_ask())
    }

    pub(crate) fn permission_tool(&self) -> Option<&crate::agent_activity::ToolUse> {
        self.permission_tool
            .as_ref()
            .filter(|_| self.waiting_on_own_ask())
    }

    pub fn plan_excerpt(&self) -> Option<&str> {
        self.plan_excerpt
            .as_deref()
            .filter(|_| self.waiting_on_own_ask())
    }

    pub(crate) fn queued_question(&self) -> Option<&crate::agents::QueuedAsk> {
        self.queued_asks
            .first()
            .filter(|_| matches!(self.status, AgentStatus::Running | AgentStatus::Waiting))
    }

    pub(crate) fn current_tool(&self) -> Option<&crate::agent_activity::ToolUse> {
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

    pub(crate) fn current_sub_agents(&self) -> impl Iterator<Item = &SidebarSubAgent> {
        self.sub_agents.iter().filter(|child| !child.prior_turn)
    }

    pub(crate) fn cost_usd(&self) -> Option<f64> {
        crate::agents::spending::sum_optional_cost(
            self.context
                .as_ref()
                .and_then(|context| context.cost.as_ref())
                .and_then(|cost| cost.total_cost_usd),
            self.delegated_cost_usd,
        )
    }

    pub(crate) fn activity_description(&self) -> Option<&str> {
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

    pub(crate) fn context_window(&self) -> Option<u64> {
        self.context
            .as_ref()
            .and_then(|context| context.tokens.as_ref())
            .and_then(|tokens| tokens.context_window_size)
            .filter(|window| *window > 0)
            .or_else(|| self.usage.context_window.filter(|window| *window > 0))
    }

    fn context_fill_with_default(&self, default_window: Option<u64>) -> Option<ContextFill> {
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

    pub(crate) fn context_fill(&self) -> Option<ContextFill> {
        self.context_fill_with_default(None)
    }

    #[cfg(test)]
    pub(crate) fn call_split(&self) -> Option<CallSplit> {
        self.context_reading().and_then(JoinedContextReading::call)
    }

    pub(crate) fn has_session_history(&self) -> bool {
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
    pub(crate) fn is_idle(&self) -> bool {
        *self == Self::Idle
    }

    pub(crate) fn is_busy(&self) -> bool {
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

fn turn_phase_is_idle(phase: &TurnPhase) -> bool {
    *phase == TurnPhase::Idle
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubAgentTokens {
    Window(u64),
    Total(u64),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarSubAgent {
    pub id: String,
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<PaneId>,
    #[serde(default)]
    pub prior_turn: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reopenable: bool,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub petname: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provider_native: bool,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<crate::agents::SubagentOutcome>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stalled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<SubAgentTokens>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub compaction_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rested_at: Option<Timestamp>,
    pub last_activity: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at: Option<Timestamp>,
}

impl SidebarSubAgent {
    pub fn holds_parent_turn(&self) -> bool {
        self.status == AgentStatus::Running
    }

    pub(crate) fn effective_quiet_since(&self) -> Timestamp {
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

    pub(crate) fn reported_outcome(&self) -> Option<crate::agents::SubagentOutcome> {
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
