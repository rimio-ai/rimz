use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tracing::debug;

use super::fold::ResumeOutcome;
#[cfg(test)]
use super::fold::agent_rollup_with_carryover;
use super::panes::SidebarOwnView;
use super::row::{PaneAgent, SidebarRow};
use crate::agents::AgentState;
use crate::agents::SpendTally;
use crate::agents::context::record::AgentContextRecord;
use crate::ids::{AgentKind, AgentSessionId, PaneId, WorkspaceId};
#[cfg(test)]
use crate::store::event::EventEnvelope;
use crate::store::event_log::{self};
use crate::store::subagent_context::SubagentContextRecord;
use crate::workspace::RootClass;

mod aggregate;
mod budget;
mod layout;
mod live;
mod model;
mod providers;
mod reap;
mod score;

use providers::format_plan_label;
pub(crate) use providers::sort_windows;

pub(crate) use budget::{
    BalanceBar, BalanceBarKind, CreditDisplay, ProviderBar, ProviderBudget, WindowReading,
};
pub use layout::{AgentWorktreeGroup, group_live_agents_by_worktree};
pub(crate) use layout::{HeldRank, group_partition};
use model::cohort_team;
pub use model::{
    DailyBudgetView, InboxKey, InboxTier, NeedsYou, NeedsYouAsk, PrStack, PresenceSample,
    ProviderPlan, RedeemForecast, RemoteControlBadge, SidebarCohortEffort, SidebarInactive,
    SidebarLinkFreshness, SidebarLinkHealth, SidebarPipeline, SidebarPlace, SidebarPresence,
    SidebarProviderPanel, SidebarSeatEffort, SidebarStallItem, SidebarStallPhase,
    SidebarStallResource, SidebarStatusCount, SidebarUnitKey, SidebarUpload, SidebarWorkflow,
    SidebarWorkflowStep, SidebarWorktreeGroup, SidebarWorktreeKind, StackPr, ThrottleNotice,
    UnitStatus, WaitClock, WorktreeCi, WorktreeMarker, WorktreePrQueue, WorktreePrState,
    WorktreeTrunkSync, agent_idle_since, card_status, inbox_key, needs_you, rowless_label,
};
pub(crate) use model::{PipelinePosition, actionable_unread_count, lead_unread_row, triage_key};
pub(crate) use reap::RuntimeReapInputs;

#[cfg(test)]
pub(super) use aggregate::{attach_sub_agents, sub_agent_from_state};
#[cfg(test)]
pub(super) use live::row_from_agent;
#[cfg(test)]
pub(crate) use live::row_identity_violations;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruthNotice {
    pub carried: usize,
    pub since_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pane_ids: Vec<PaneId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDrainerOutage {
    pub since: Timestamp,
    pub agents: Vec<HookDrainerOutageAgent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDrainLag {
    pub since: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_frames: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDrainerOutageAgent {
    pub agent_kind: AgentKind,
    pub agent_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedSettings {
    pub count: usize,
    pub digest: String,
}

impl SkippedSettings {
    pub(crate) fn of(skipped: &[crate::workspace::record::SkippedSetting]) -> Option<Self> {
        use sha2::{Digest, Sha256};

        if skipped.is_empty() {
            return None;
        }
        let mut pairs = skipped
            .iter()
            .map(|entry| (entry.setting.as_str(), entry.message.as_str()))
            .collect::<Vec<_>>();
        pairs.sort_unstable();
        let mut hasher = Sha256::new();
        for field in pairs
            .iter()
            .flat_map(|&(setting, message)| [setting, message])
        {
            hasher.update((field.len() as u64).to_le_bytes());
            hasher.update(field.as_bytes());
        }
        Some(Self {
            count: skipped.len(),
            digest: hex::encode(hasher.finalize()),
        })
    }
}

fn default_root_class() -> RootClass {
    RootClass::Repo
}

fn fenced_sessions_is_empty(sessions: &Arc<BTreeSet<(AgentKind, AgentSessionId)>>) -> bool {
    sessions.is_empty()
}

fn agent_panes_is_empty(panes: &Arc<Vec<PaneAgent>>) -> bool {
    panes.is_empty()
}

pub const SNAPSHOT_VERSION: u32 = 158;

pub fn find_agent<'a>(
    agents: &'a [AgentState],
    kind: &str,
    agent_id: &AgentSessionId,
) -> Option<&'a AgentState> {
    agents
        .iter()
        .find(|state| state.kind == kind && state.agent_id == *agent_id)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarSnapshot {
    #[serde(default)]
    pub snapshot_version: u32,
    pub workspace_id: WorkspaceId,
    pub display_name: String,
    pub generated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_settings: Option<SkippedSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panes_produced_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panes_observed_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub viewed_panes: Vec<PaneId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_views: Vec<crate::pane::ClientPaneView>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub typing_until: HashMap<PaneId, Timestamp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_modes: Vec<crate::pane::ClientRoomMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_session_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_pane: Option<PaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<SidebarPresence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truth_degraded: Option<TruthNotice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_drainer_outage: Option<HookDrainerOutage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_drain_lag: Option<HookDrainLag>,
    #[serde(skip, default = "Timestamp::now")]
    pub now: Timestamp,
    pub worktree_groups: Arc<Vec<SidebarWorktreeGroup>>,
    pub agents: Arc<Vec<AgentState>>,
    #[serde(default)]
    pub wired_kinds: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub untracked_kinds: BTreeMap<String, crate::agents::NotTracked>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub wired_default_models: BTreeMap<String, String>,
    #[serde(skip)]
    pub(crate) own_lanes: BTreeMap<String, crate::ids::Lane>,
    #[serde(default, skip_serializing_if = "agent_panes_is_empty")]
    pub agent_panes: Arc<Vec<PaneAgent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_view: Option<SidebarOwnView>,
    #[serde(default)]
    pub only_daemon_view_remains: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktree_roots: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub worktree_channels: BTreeMap<PathBuf, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_home: Option<PathBuf>,
    #[serde(default = "default_root_class")]
    pub root_class: RootClass,
    #[serde(default)]
    pub sidebar: crate::config::SidebarConfig,
    #[serde(default)]
    pub theme: crate::config::ThemeConfig,
    #[serde(default)]
    pub keys: crate::config::keys::sidebar::SidebarKeymap,
    #[serde(default)]
    pub attention: crate::config::AttentionConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<SidebarProviderPanel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_tally: Option<Arc<SpendTally>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_value_tally: Option<Arc<SpendTally>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today_spend_live_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today_spend_epoch_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_day_spend_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_day_spend_epoch_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_budget: Option<DailyBudgetView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<SidebarLinkHealth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<SidebarUpload>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stall: Vec<SidebarStallItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflects_log: Option<event_log::LogExtent>,
    #[serde(default, skip_serializing_if = "fenced_sessions_is_empty")]
    pub fenced_sessions: Arc<BTreeSet<(AgentKind, AgentSessionId)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_outcomes: Option<Arc<[ResumeOutcome]>>,
    #[serde(default)]
    pub throttle_notices: Vec<ThrottleNotice>,
}

impl SidebarSnapshot {
    #[cfg(feature = "testkit")]
    pub(crate) fn score_scenario_rows(&mut self) {
        let windows = aggregate::AttentionWindows::from_config(&self.attention);
        for group in Arc::make_mut(&mut self.worktree_groups) {
            aggregate::stamp_attention(
                Arc::make_mut(&mut group.rows).as_mut_slice(),
                self.now,
                windows,
            );
        }
    }

    pub(crate) fn row_owning_pane(&self, pane: &PaneId) -> Option<&SidebarRow> {
        let own = |row: &&SidebarRow| row.pane.as_ref().is_some_and(|own| &own.pane_id == pane);
        self.rows()
            .find(own)
            .or_else(|| self.rows().find(|row| row.pane_ids().any(|id| id == pane)))
    }

    pub fn live_agent_pane(&self, kind: &AgentKind, agent_id: &AgentSessionId) -> Option<PaneId> {
        self.agent_panes
            .iter()
            .find(|pane| &pane.kind == kind && pane.agent_id.as_ref() == Some(agent_id))
            .map(|pane| pane.pane_id.clone())
    }

    #[cfg(test)]
    pub(crate) fn build(
        workspace_id: WorkspaceId,
        events: Vec<EventEnvelope>,
        now: Timestamp,
    ) -> Self {
        Self::build_with_carryover(workspace_id, events, Vec::new(), now)
    }

    #[cfg(test)]
    pub(crate) fn build_with_carryover(
        workspace_id: WorkspaceId,
        events: Vec<EventEnvelope>,
        carryover_agents: Vec<AgentState>,
        now: Timestamp,
    ) -> Self {
        let agents = agent_rollup_with_carryover(&events, carryover_agents);
        Self::build_with_agents(workspace_id, agents, now)
    }

    pub fn build_with_agents(
        workspace_id: WorkspaceId,
        agents: Vec<AgentState>,
        now: Timestamp,
    ) -> Self {
        let display_name = workspace_id.as_str().to_owned();
        Self {
            snapshot_version: SNAPSHOT_VERSION,
            workspace_id,
            display_name,
            generated_at: now,
            skipped_settings: None,
            panes_produced_at_ms: None,
            panes_observed_at_ms: None,
            viewed_panes: Vec::new(),
            client_views: Vec::new(),
            typing_until: HashMap::new(),
            client_modes: Vec::new(),
            pane_session_name: None,
            focused_pane: None,
            presence: None,
            truth_degraded: None,
            hook_drainer_outage: None,
            hook_drain_lag: None,
            now,
            worktree_groups: Vec::new().into(),
            agents: Arc::new(agents),
            wired_kinds: Vec::new(),
            untracked_kinds: BTreeMap::new(),
            wired_default_models: BTreeMap::new(),
            own_lanes: BTreeMap::new(),
            agent_panes: Vec::new().into(),
            own_view: None,
            only_daemon_view_remains: false,
            project_root: None,
            worktree_roots: Vec::new(),
            worktree_channels: BTreeMap::new(),
            worktree_home: None,
            root_class: default_root_class(),
            sidebar: crate::config::SidebarConfig::default(),
            theme: crate::config::ThemeConfig::default(),
            keys: Default::default(),
            attention: crate::config::AttentionConfig::default(),
            providers: Vec::new(),
            value_tally: None,
            workspace_value_tally: None,
            today_spend_live_usd: None,
            today_spend_epoch_secs: None,
            fleet_day_spend_usd: None,
            fleet_day_spend_epoch_secs: None,
            fleet_budget: None,
            link: None,
            upload: None,
            stall: Vec::new(),
            reflects_log: None,
            fenced_sessions: Arc::default(),
            resume_outcomes: Some(Arc::default()),
            throttle_notices: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn root_agents(&self) -> impl Iterator<Item = &AgentState> {
        self.agents
            .iter()
            .filter(|agent| agent.parent_agent_id.is_none())
    }

    pub fn rows(&self) -> impl Iterator<Item = &SidebarRow> {
        self.worktree_groups
            .iter()
            .flat_map(|group| group.rows.iter())
    }

    pub fn rows_mut(&mut self) -> impl Iterator<Item = &mut SidebarRow> {
        Arc::make_mut(&mut self.worktree_groups)
            .iter_mut()
            .flat_map(|group| Arc::make_mut(&mut group.rows).iter_mut())
    }

    pub fn with_project_root(mut self, project_root: Option<PathBuf>) -> Self {
        self.project_root = project_root;
        self
    }

    pub fn with_worktree_roots(
        mut self,
        worktree_roots: Vec<PathBuf>,
        worktree_channels: BTreeMap<PathBuf, String>,
    ) -> Self {
        self.worktree_roots = worktree_roots;
        self.worktree_channels = worktree_channels;
        self
    }

    pub fn with_worktree_home(mut self, worktree_home: Option<PathBuf>) -> Self {
        self.worktree_home =
            worktree_home.map(|path| crate::utils::path::normalize_path_lexical(&path));
        self
    }

    pub(crate) fn with_root_class(mut self, root_class: RootClass) -> Self {
        self.root_class = root_class;
        self
    }

    pub fn apply_machine_config(&mut self, config: &crate::config::MachineConfig) {
        #[cfg(any(test, feature = "testkit"))]
        crate::testkit::host_pass::count(crate::testkit::host_pass::Counter::ApplyMachineConfig);
        self.sidebar = config.sidebar.clone();
        self.theme = config.theme.clone();
        self.keys = config.sidebar_keymap();
        self.attention = config.agents.attention;
    }

    pub(crate) fn process_attention_facts(&self, active_ms: i64) -> (bool, bool, u32) {
        let active_at = Timestamp::from_millisecond(active_ms).unwrap_or(self.now);
        score::attention_facts(
            None,
            score::age_secs(self.now, active_at),
            aggregate::AttentionWindows::from_config(&self.attention),
        )
    }

    pub(crate) fn project_stuck_stages(&mut self) {
        use crate::agents::AgentStatus;

        let windows = aggregate::AttentionWindows::from_config(&self.attention);
        for group in Arc::make_mut(&mut self.worktree_groups) {
            group.stalled_since = None;
            let Some(pipeline) = group
                .pipeline
                .as_ref()
                .filter(|pipeline| pipeline.position() != PipelinePosition::Done)
            else {
                continue;
            };
            let Some(owner) = group.pipeline_owner() else {
                continue;
            };
            let unit = group.unit_key(owner);
            let members = group.rows.iter().filter(|row| group.unit_key(row) == unit);
            if members.clone().any(|row| {
                !matches!(
                    row.attention_status(),
                    Some(AgentStatus::Idle | AgentStatus::Success)
                )
            }) {
                continue;
            }
            let latest = members
                .map(|row| row.last_activity)
                .chain(pipeline.stage_started_at)
                .fold(owner.last_activity, std::cmp::max);
            let age = self.now.duration_since(latest).as_secs();
            if age < i64::from(windows.stage_stalled_after_secs) {
                continue;
            }
            let owner_id = owner.id.clone();
            let label = format!(
                "stage {}: nothing running {}",
                pipeline.stage,
                crate::utils::time::format_duration_coarse(age)
            );
            let rows = Arc::make_mut(&mut group.rows);
            let Some(card) = rows
                .iter_mut()
                .find(|row| row.id == owner_id)
                .and_then(SidebarRow::as_agent_mut)
            else {
                continue;
            };
            card.status = AgentStatus::Failed;
            card.turn_error_label = Some(label);
            group.stalled_since = Some(latest);
            aggregate::stamp_attention(rows, self.now, windows);
            layout::refresh_overlay_group(group, self.now, windows);
        }
    }

    pub fn with_agent_context(mut self, records: Vec<AgentContextRecord>) -> Self {
        if records.is_empty() {
            return self;
        }
        let mut by_key: BTreeMap<(AgentKind, AgentSessionId), _> = records
            .into_iter()
            .map(|record| ((record.kind, record.agent_id), record.context))
            .collect();
        if Arc::strong_count(&self.agents) > 1 {
            super::count_rows_materialized(self.agents.len() as u64);
        }
        for agent in Arc::make_mut(&mut self.agents) {
            if let Some(context) = by_key.remove(&(agent.kind.clone(), agent.agent_id.clone())) {
                agent.attach_context(Some(context));
            }
        }
        self
    }

    pub fn with_subagent_context(mut self, records: Vec<SubagentContextRecord>) -> Self {
        if records.is_empty() {
            return self;
        }
        let mut by_key: BTreeMap<(AgentKind, AgentSessionId), _> = records
            .into_iter()
            .map(|record| ((record.kind, record.agent_id), record.context))
            .collect();
        for agent in Arc::make_mut(&mut self.agents) {
            if let Some(context) = by_key.remove(&(agent.kind.clone(), agent.agent_id.clone())) {
                if agent.task.is_none() {
                    agent.task = context.agent_type;
                }
                if agent.model.is_none() {
                    agent.model = context.model;
                }
                if agent.effort.is_none() {
                    agent.effort = context.effort;
                }
                agent.subagent_description = context.description;
                agent.subagent_cost_usd = context.cost_usd;
                agent.subagent_started_at = context.started_at;
                if let Some(usage) = context.usage {
                    agent.usage = agent.usage.merge(Some(&usage), None);
                }
            }
        }
        for key in by_key.keys() {
            debug!(
                target: "rimz::sidebar::subagent",
                kind = %key.0,
                agent_id = %key.1,
                "subagent context sidecar has no matching agent row — possible id mismatch",
            );
        }
        self
    }
}

#[cfg(test)]
mod tests;
