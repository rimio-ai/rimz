use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::agents::{AgentState, AgentStatus, AskKind, ParkDemotion, TurnPhase};
use crate::agents::{
    Entitlement, ExtraCredits, ProviderAccountScope, RateLimitWindow, ResetCredits, SpendTally,
    WalletBalance,
};
use crate::config::{GlyphRole, PaletteRole};
use crate::ids::LinkTier;
use crate::store::snapshot::row::{SidebarRow, SidebarSubAgent};
use crate::theme::{Palette, Tone};

pub fn agent_idle_since(agent: &AgentState, row: Option<&SidebarRow>) -> jiff::Timestamp {
    row.map_or_else(|| agent.effective_last_activity(), SidebarRow::idle_since)
}

pub fn card_status(
    agent: &AgentState,
    row: Option<&SidebarRow>,
    child: Option<&SidebarSubAgent>,
    demotion: &ParkDemotion,
    now: jiff::Timestamp,
) -> (AgentStatus, TurnPhase) {
    if let Some(card) = row.and_then(SidebarRow::as_agent) {
        return (card.status, card.phase);
    }
    if let Some(child) = child {
        return (child.status, child.phase);
    }
    agent.rowless_status(demotion, now)
}

pub fn rowless_label(
    agent: &AgentState,
    child: Option<&SidebarSubAgent>,
    demotion: &ParkDemotion,
    now: jiff::Timestamp,
) -> Option<String> {
    let line = child.and_then(|child| child.turn_error_label.clone());
    line.or_else(|| match agent.ended_at {
        Some(_) => agent.displayed_turn_error_label(now),
        None => agent.rowless_card(demotion, now).2,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitClock {
    Asked,
    Raised,
    ReviewShown,
    NoRequest,
    Activity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NeedsYouAsk {
    Kind(AskKind),
    Delegated { child: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeedsYou {
    pub status: AgentStatus,
    pub reason: Option<String>,
    pub since: jiff::Timestamp,
    pub clock: WaitClock,
    pub ask: Option<NeedsYouAsk>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InboxTier {
    NeedsYou,
    Unread,
    Rest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct InboxKey {
    tier: InboxTier,
    status_rank: u8,
    since: Option<jiff::Timestamp>,
    ordinal: usize,
}

impl InboxKey {
    pub fn tier(&self) -> InboxTier {
        self.tier
    }
}

pub fn inbox_key(
    status: Option<AgentStatus>,
    unread: bool,
    last_activity: jiff::Timestamp,
    needs: Option<&NeedsYou>,
    ordinal: usize,
) -> InboxKey {
    if let Some(status) = status.filter(|status| status.is_actionable()) {
        return InboxKey {
            tier: InboxTier::NeedsYou,
            status_rank: u8::from(status != AgentStatus::Waiting),
            since: Some(needs.map_or(last_activity, |needs| needs.since)),
            ordinal,
        };
    }
    if unread {
        return InboxKey {
            tier: InboxTier::Unread,
            status_rank: 0,
            since: None,
            ordinal,
        };
    }
    InboxKey {
        tier: InboxTier::Rest,
        status_rank: 0,
        since: None,
        ordinal,
    }
}

pub fn needs_you(
    agent: &crate::agents::AgentState,
    row: Option<&SidebarRow>,
    child: Option<&SidebarSubAgent>,
    demotion: &crate::agents::ParkDemotion,
    now: jiff::Timestamp,
) -> Option<NeedsYou> {
    use crate::store::snapshot::row::{AgentCard, CardDescription};

    let drawn = row.and_then(|row| row.attention_status().zip(row.as_agent()));
    let (status, phase) = match drawn {
        Some((status, card)) => (status, card.phase),
        None => card_status(agent, row, child, demotion, now),
    };
    if !status.is_attention() {
        return None;
    }
    let fallback;
    let card = match drawn {
        Some((_, card)) => card,
        None => {
            let mut card = AgentCard::from_agent(agent, now);
            card.status = status;
            card.phase = phase;
            card.turn_error_label = rowless_label(agent, child, demotion, now);
            let (rest_status, rest_phase) = agent.rowless_status(demotion, now);
            if status == AgentStatus::Waiting
                && card.ask_detail.is_none()
                && card.turn_error_label.is_none()
                && agent.attention_ask(now).is_none()
                && agent.ended_at.is_none()
                && let Some(ask) = crate::agents::state::raised_ask_lifts(
                    rest_status,
                    rest_phase,
                    agent.raised_ask.as_ref(),
                )
            {
                card.ask_detail = ask.detail();
                card.overlay_raised_at = Some(agent.raised_ask_overlay_at(ask));
            }
            fallback = card;
            &fallback
        }
    };
    if let Some(wait) = card.delegated_wait.as_ref() {
        return Some(NeedsYou {
            status,
            reason: Some(wait.label()),
            since: row.map_or(agent.last_activity, |row| row.last_activity),
            clock: WaitClock::Activity,
            ask: Some(NeedsYouAsk::Delegated {
                child: wait.handle.clone(),
            }),
        });
    }
    if card.status == AgentStatus::Waiting
        && let Some(since) = card.overlay_raised_at
    {
        let is_raised = agent
            .raised_ask
            .as_ref()
            .is_some_and(|ask| since == agent.raised_ask_overlay_at(ask));
        let (clock, ask) = if is_raised {
            (
                WaitClock::Raised,
                Some(NeedsYouAsk::Kind(AskKind::Question)),
            )
        } else {
            (WaitClock::NoRequest, None)
        };
        return Some(NeedsYou {
            status,
            reason: card
                .ask_detail
                .clone()
                .or_else(|| card.turn_error_label.clone()),
            since,
            clock,
            ask,
        });
    }
    let ask = agent.attention_ask(now);
    let reason = ask
        .and_then(|ask| ask.detail.clone())
        .or_else(|| match card.description(now) {
            CardDescription::Error(text)
            | CardDescription::Retrying(text)
            | CardDescription::Wait(text)
            | CardDescription::Activity(text)
            | CardDescription::PredecessorEnded(text) => Some(text),
            CardDescription::None => None,
        });
    let (since, clock, ask) = match ask {
        Some(ask) => {
            let (since, clock) = match agent.permission_review_until() {
                Some(until) => (until, WaitClock::ReviewShown),
                None => (ask.since, WaitClock::Asked),
            };
            (since, clock, Some(NeedsYouAsk::Kind(ask.kind)))
        }
        None => {
            let last_activity =
                row.map_or_else(|| agent.effective_last_activity(), |row| row.last_activity);
            let ask = (status == AgentStatus::Waiting
                && crate::agents::settled_outcome(
                    agent.status,
                    card.context.as_ref(),
                    last_activity,
                ) == Some(crate::agents::TurnSettleOutcome::PlanProposed))
            .then_some(NeedsYouAsk::Kind(AskKind::PlanApproval));
            (last_activity, WaitClock::Activity, ask)
        }
    };
    Some(NeedsYou {
        status,
        reason,
        since,
        clock,
        ask,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThrottleNotice {
    pub kind: crate::ids::HoldKind,
    pub reason: String,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DailyBudgetView {
    pub cap_usd: f64,
    pub spend_usd: f64,
    pub parked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedeemForecast {
    Manual,
    Armed,
    Holding,
    Soon,
    Now,
    NowWaiting,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteControlBadge {
    #[default]
    Hidden,
    Healthy,
    Down,
    OffForRun,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderPlan {
    pub tier: String,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarProviderPanel {
    pub kind: String,
    #[serde(default, skip_serializing_if = "crate::ids::LoginName::is_default")]
    pub account: crate::ids::LoginName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    #[serde(default, skip_serializing_if = "ProviderAccountScope::is_kind_wide")]
    pub account_scope: ProviderAccountScope,
    #[serde(default)]
    pub entitlement: Entitlement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    pub product_name: String,
    pub art: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub art_tints: Vec<crate::agents::EmblemTint>,
    pub color: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_rgb: Option<(u8, u8, u8)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_role: Option<PaletteRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<ProviderPlan>,
    pub metered: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undecided: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logged_in: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternates: Vec<SidebarProviderPanel>,
    #[serde(default)]
    pub remote_control: RemoteControlBadge,
    #[serde(default)]
    pub active_sessions: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spending: Option<Arc<SpendTally>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_budget: Option<DailyBudgetView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month_budget: Option<DailyBudgetView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_credits: Option<ExtraCredits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCredits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<Vec<WalletBalance>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redeem_forecast: Option<RedeemForecast>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub window_placeholders: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<RateLimitWindow>,
}

impl SidebarProviderPanel {
    pub(crate) fn plan_label(&self) -> Option<String> {
        self.plan
            .as_ref()
            .map(|plan| super::format_plan_label(&self.kind, &plan.tier, plan.name.as_deref()))
    }

    pub(crate) fn for_sub_provider(&self, provider: &str) -> Option<&Self> {
        std::iter::once(self)
            .chain(&self.alternates)
            .find(|panel| panel.sub_provider.as_deref() == Some(provider))
    }

    pub(crate) fn for_each_credential_mut(&mut self, mut update: impl FnMut(&mut Self)) {
        update(self);
        self.alternates.iter_mut().for_each(update);
    }

    pub(crate) fn is_api_key(&self) -> bool {
        !self.metered && !self.undecided
    }

    pub(crate) fn reads_unmetered_usage(&self) -> bool {
        self.is_api_key() && self.logged_in && kind_reads_unmetered_usage(&self.kind)
    }

    pub(crate) fn login_key(&self) -> crate::ids::LoginKey {
        crate::ids::LoginKey {
            kind: crate::ids::AgentKind::new_unchecked(&self.kind),
            name: self.account.clone(),
        }
    }

    pub fn value_state(
        &self,
        value: crate::agents::ProviderPanelValue,
        now: jiff::Timestamp,
    ) -> crate::agents::ValueState {
        let reported = match value {
            crate::agents::ProviderPanelValue::Version => self
                .version
                .as_deref()
                .is_some_and(|version| !version.is_empty()),
            crate::agents::ProviderPanelValue::Plan => self.plan.is_some(),
            crate::agents::ProviderPanelValue::UsageWindows => self.has_reported_usage_windows(now),
            crate::agents::ProviderPanelValue::Credits => self.has_reported_credits(),
            crate::agents::ProviderPanelValue::SpendingStats => self.spending.is_some(),
            crate::agents::ProviderPanelValue::ResetForecast => self.redeem_forecast.is_some(),
        };
        crate::agents::value_state_for_kind(
            self.kind.as_str(),
            crate::agents::ValueClass::Panel(value),
            reported,
        )
    }
}

pub(super) fn kind_reads_unmetered_usage(kind: &str) -> bool {
    crate::agents::find_definition(kind).is_some_and(|adapter| adapter.reads_unmetered_usage())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarWorktreeKind {
    Channel,
    Worktree,
    Root,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeTrunkSync {
    Pristine,
    Diverged,
    Merged,
    Reconciling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreePrState {
    Open,
    Closed,
    Merged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreePrQueue {
    Queued,
    Dequeued,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeCi {
    Pending,
    Passing,
    Failing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeMarker {
    Reconciling,
    PrDequeued,
    PrConflict,
    PrQueued,
    PrOpen,
    PrMerged,
    PrClosed,
    TrunkMerged,
    TrunkPristine,
    TrunkDiverged,
}

impl WorktreeMarker {
    pub fn glyph(self) -> GlyphRole {
        match self {
            Self::Reconciling => GlyphRole::WorktreeReconciling,
            Self::PrDequeued | Self::PrQueued => GlyphRole::WorktreePrQueue,
            Self::PrConflict => GlyphRole::WorktreePrConflict,
            Self::PrOpen => GlyphRole::WorktreePrOpen,
            Self::PrMerged | Self::TrunkMerged => GlyphRole::WorktreeTrunkMerge,
            Self::PrClosed => GlyphRole::WorktreePrClosed,
            Self::TrunkPristine => GlyphRole::WorktreeTrunkEqual,
            Self::TrunkDiverged => GlyphRole::WorktreeTrunkBranch,
        }
    }

    pub fn tone(self, palette: &Palette) -> Tone {
        match self {
            Self::Reconciling => palette.warn,
            Self::PrDequeued | Self::PrClosed => palette.alarm,
            Self::PrConflict => palette.caution,
            Self::PrQueued | Self::PrOpen => palette.cool,
            Self::PrMerged | Self::TrunkMerged => palette.muted,
            Self::TrunkPristine => palette.faint,
            Self::TrunkDiverged => palette.body,
        }
    }
}

impl WorktreeCi {
    pub fn glyph(self) -> GlyphRole {
        match self {
            Self::Pending => GlyphRole::WorktreeCiPending,
            Self::Passing => GlyphRole::WorktreeCiPassing,
            Self::Failing => GlyphRole::WorktreeCiFailing,
        }
    }

    pub fn tone(self, palette: &Palette) -> Tone {
        match self {
            Self::Pending => palette.warn,
            Self::Passing => palette.good,
            Self::Failing => palette.alarm,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SidebarSeatEffort {
    pub cost_usd: Option<f64>,
    pub tokens: crate::agents::spending::EffortTokens,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SidebarCohortEffort {
    pub cost_usd: Option<f64>,
    pub tokens: crate::agents::spending::EffortTokens,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub seats: BTreeMap<String, SidebarSeatEffort>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarPipeline {
    pub stages: Vec<String>,
    pub stage: String,
    pub owner: Option<String>,
    pub started_at: Option<jiff::Timestamp>,
    pub stage_started_at: Option<jiff::Timestamp>,
    #[serde(default)]
    pub stage_prior_secs: u64,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub visited: BTreeSet<String>,
    pub done_at: Option<jiff::Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelinePosition {
    At(usize),
    Done,
    Undeclared,
}

impl SidebarPipeline {
    pub(crate) fn position(&self) -> PipelinePosition {
        if self.stage == crate::config::DONE_STAGE {
            return PipelinePosition::Done;
        }
        self.stages
            .iter()
            .position(|stage| stage == &self.stage)
            .map_or(PipelinePosition::Undeclared, PipelinePosition::At)
    }

    pub(crate) fn span_secs(&self, now: jiff::Timestamp) -> Option<u64> {
        if self.position() == PipelinePosition::Done {
            return None;
        }
        let start = self.stage_started_at?;
        if start > now {
            return None;
        }
        Some(self.stage_prior_secs + u64::try_from(now.duration_since(start).as_secs()).ok()?)
    }

    pub(crate) fn total_secs(&self, now: jiff::Timestamp) -> Option<u64> {
        let start = self.started_at?;
        let end = if self.position() == PipelinePosition::Done {
            now.min(self.done_at?)
        } else {
            now
        };
        if start > end {
            return None;
        }
        u64::try_from(end.duration_since(start).as_secs()).ok()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrStack {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub below: Vec<StackPr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub above: Vec<Vec<StackPr>>,
}

impl PrStack {
    pub fn is_empty(&self) -> bool {
        self.below.is_empty() && self.above.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackPr {
    #[serde(default)]
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarInactive {
    Landed,
    Unlanded,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarWorkflow {
    pub run: crate::ids::WorkflowRunId,
    pub workflow: String,
    pub scope_path: String,
    pub step: Option<SidebarWorkflowStep>,
    pub open: usize,
    pub created_at: jiff::Timestamp,
    pub agent: Option<(crate::ids::AgentKind, crate::ids::AgentSessionId)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarWorkflowStep {
    pub summary: String,
    pub word: String,
    pub asking: bool,
    pub opened: jiff::Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarPlace {
    pub path: std::path::PathBuf,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foreign: bool,
}

impl SidebarPlace {
    pub fn foreign_qualifier(&self, label: &str) -> Option<String> {
        let folder = self
            .path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy();
        (self.foreign && folder != label).then(|| folder.into_owned())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarWorktreeGroup {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_qualifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub kind: SidebarWorktreeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<SidebarPlace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cohort_effort: Option<SidebarCohortEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<SidebarPipeline>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<SidebarWorkflow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_since: Option<jiff::Timestamp>,
    pub status_counts: Vec<SidebarStatusCount>,
    pub rows: std::sync::Arc<Vec<SidebarRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_removed: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits_ahead: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits_behind: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trunk: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_lane: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive: Option<SidebarInactive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trunk_sync: Option<WorktreeTrunkSync>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_state: Option<WorktreePrState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_queue: Option<WorktreePrQueue>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pr_conflicting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<WorktreeCi>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "PrStack::is_empty")]
    pub pr_stack: PrStack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SidebarUnitKey<'a> {
    Team(&'a str),
    Solo(&'a str),
}

pub struct UnitStatus {
    buckets: Vec<AgentStatus>,
    calm_carrier: CalmCarrier,
}

enum CalmCarrier {
    Matching,
    Owner(String),
    All,
}

impl UnitStatus {
    pub fn from_members<'a>(
        members: impl IntoIterator<Item = (AgentStatus, bool, &'a str)>,
        pipeline: Option<&SidebarPipeline>,
    ) -> Self {
        use AgentStatus::*;
        let members = members.into_iter().collect::<Vec<_>>();
        let owner = members
            .iter()
            .find(|(_, owner, _)| *owner)
            .map(|(status, _, id)| (*status, *id));
        let mut buckets = [Failed, Waiting, Paused]
            .into_iter()
            .filter(|status| members.iter().any(|(member, _, _)| member == status))
            .collect::<Vec<_>>();
        let (calm, calm_carrier) = match (pipeline, owner) {
            (Some(pipeline), _) if pipeline.position() == PipelinePosition::Done => {
                (Some(Success), CalmCarrier::All)
            }
            (Some(_), Some((status, owner_id))) => (
                match status {
                    Running | Sleeping => Some(status),
                    Idle | Success => Some(Idle),
                    Failed | Waiting | Paused => None,
                },
                CalmCarrier::Owner(owner_id.to_owned()),
            ),
            _ => (
                [Running, Sleeping, Idle, Success]
                    .into_iter()
                    .find(|status| members.iter().any(|(member, _, _)| member == status)),
                CalmCarrier::Matching,
            ),
        };
        if let Some(calm) = calm
            && (calm == Running || buckets.is_empty())
        {
            buckets.push(calm);
        }
        Self {
            buckets,
            calm_carrier,
        }
    }

    pub(crate) fn buckets(&self) -> &[AgentStatus] {
        &self.buckets
    }

    pub(crate) fn carries(&self, row: &SidebarRow, bucket: AgentStatus) -> bool {
        if !self.buckets.contains(&bucket) {
            return false;
        }
        if bucket.is_attention() {
            return row.attention_status() == Some(bucket);
        }
        match &self.calm_carrier {
            CalmCarrier::Matching => row.attention_status() == Some(bucket),
            CalmCarrier::Owner(owner_id) => row.id == *owner_id,
            CalmCarrier::All => true,
        }
    }

    pub fn headline(&self) -> AgentStatus {
        self.buckets.first().copied().unwrap_or(AgentStatus::Idle)
    }

    pub fn is_board_done(&self) -> bool {
        matches!(self.calm_carrier, CalmCarrier::All)
    }
}

impl SidebarWorktreeGroup {
    pub(crate) fn header_branch(&self) -> Option<&str> {
        super::layout::shown_branch(self.branch.as_deref(), &self.label)
    }

    pub fn worktree_backed(&self) -> bool {
        self.kind == SidebarWorktreeKind::Channel && self.place.is_some()
    }

    pub(crate) fn git_checkout(&self) -> Option<&std::path::Path> {
        match self.kind {
            SidebarWorktreeKind::Worktree | SidebarWorktreeKind::Channel => {
                self.place.as_ref().map(|place| place.path.as_path())
            }
            SidebarWorktreeKind::Root | SidebarWorktreeKind::External => None,
        }
    }

    pub(crate) fn stands_without_rows(&self) -> bool {
        self.pr_state == Some(WorktreePrState::Open) || !self.workflows.is_empty()
    }

    pub fn unit_statuses(&self) -> BTreeMap<SidebarUnitKey<'_>, UnitStatus> {
        let owner = self.pipeline_owner();
        let mut units: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for row in self.rows.iter() {
            let Some(status) = row.attention_status() else {
                continue;
            };
            units.entry(self.unit_key(row)).or_default().push((
                status,
                owner.is_some_and(|owner| owner.id == row.id),
                row.id.as_str(),
            ));
        }
        units
            .into_iter()
            .map(|(key, members)| {
                let pipeline = match key {
                    SidebarUnitKey::Team(team) if Some(team) == self.team.as_deref() => {
                        self.pipeline.as_ref()
                    }
                    _ => None,
                };
                (key, UnitStatus::from_members(members, pipeline))
            })
            .collect()
    }

    pub(crate) fn pipeline_owner(&self) -> Option<&SidebarRow> {
        if self.kind == SidebarWorktreeKind::External {
            return None;
        }
        let team = self.team.as_deref()?;
        let owner = self.pipeline.as_ref()?.owner.as_deref()?;
        self.rows.iter().find(|row| {
            row.team() == Some(team)
                && row.as_agent().and_then(|card| card.handle.as_deref()) == Some(owner)
        })
    }

    pub(crate) fn workflow_owner(&self, run: &SidebarWorkflow) -> Option<&SidebarRow> {
        let (kind, session) = run.agent.as_ref()?;
        self.rows
            .iter()
            .find(|row| row.is_agent() && row.name == kind.as_str() && row.id == session.as_str())
    }

    pub(crate) fn unit_key<'a>(&self, row: &'a SidebarRow) -> SidebarUnitKey<'a> {
        if self.kind != SidebarWorktreeKind::External
            && let Some(team) = row.team()
        {
            return SidebarUnitKey::Team(team);
        }
        SidebarUnitKey::Solo(&row.id)
    }

    pub(crate) fn collapses(&self) -> bool {
        self.inactive.is_some() && self.rows.iter().any(SidebarRow::is_agent)
    }

    pub(crate) fn row_cost_usd(&self, row: &SidebarRow) -> Option<f64> {
        let session = row
            .as_agent()
            .and_then(crate::store::snapshot::AgentCard::cost_usd);
        if self.collapses() {
            self.cohort_effort
                .as_ref()
                .and_then(|effort| effort.seats.get(row.id.as_str()))
                .and_then(|seat| seat.cost_usd)
                .or(session)
        } else {
            session
        }
    }

    pub fn row_value_state(
        &self,
        row: &SidebarRow,
        value: crate::agents::CardValue,
        now: jiff::Timestamp,
    ) -> crate::agents::ValueState {
        if value == crate::agents::CardValue::Cost {
            return row.card_value_state(value, self.row_cost_usd(row).is_some());
        }
        row.value_state(value, now)
    }

    pub fn pr_marker(&self) -> Option<WorktreeMarker> {
        Some(match (self.pr_state?, self.pr_queue) {
            (WorktreePrState::Open, Some(WorktreePrQueue::Dequeued)) => WorktreeMarker::PrDequeued,
            (WorktreePrState::Open, _) if self.pr_conflicting => WorktreeMarker::PrConflict,
            (WorktreePrState::Open, Some(WorktreePrQueue::Queued)) => WorktreeMarker::PrQueued,
            (WorktreePrState::Open, None) => WorktreeMarker::PrOpen,
            (WorktreePrState::Merged, _) => WorktreeMarker::PrMerged,
            (WorktreePrState::Closed, _) => WorktreeMarker::PrClosed,
        })
    }

    pub(crate) fn trunk_marker(&self) -> Option<WorktreeMarker> {
        let fallback = match self.trunk_sync? {
            WorktreeTrunkSync::Reconciling => return Some(WorktreeMarker::Reconciling),
            WorktreeTrunkSync::Merged => WorktreeMarker::TrunkMerged,
            WorktreeTrunkSync::Pristine => WorktreeMarker::TrunkPristine,
            WorktreeTrunkSync::Diverged => WorktreeMarker::TrunkDiverged,
        };
        Some(self.pr_marker().unwrap_or(fallback))
    }

    pub fn shows_merged_glyph(&self) -> bool {
        self.trunk_sync == Some(WorktreeTrunkSync::Merged)
            || self.pr_state == Some(WorktreePrState::Merged)
    }
}

pub(super) fn cohort_team<'a>(teams: impl IntoIterator<Item = Option<&'a str>>) -> Option<&'a str> {
    let mut unique = None;
    for team in teams.into_iter().flatten().filter(|team| !team.is_empty()) {
        match unique {
            None => unique = Some(team),
            Some(current) if current == team => {}
            Some(_) => return None,
        }
    }
    unique
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarStatusCount {
    pub status: AgentStatus,
    pub count: usize,
}

pub(crate) fn lead_unread_row(groups: &[SidebarWorktreeGroup]) -> Option<&SidebarRow> {
    groups
        .iter()
        .flat_map(|group| group.rows.iter())
        .filter(|row| row.unread)
        .filter(|row| {
            row.attention_status()
                .is_some_and(AgentStatus::is_actionable)
        })
        .min_by_key(|row| row.last_activity)
}

pub(crate) fn triage_key(row: &SidebarRow) -> Option<(u8, jiff::Timestamp)> {
    let status = row.attention_status()?;
    if row.unread && status.needs_a_look() {
        Some((0, row.last_activity))
    } else if !row.unread && status.is_actionable() {
        Some((1, row.last_activity))
    } else {
        None
    }
}

pub(crate) fn actionable_unread_count(groups: &[SidebarWorktreeGroup]) -> usize {
    groups
        .iter()
        .map(|group| {
            group
                .rows
                .iter()
                .filter(|row| {
                    row.unread
                        && row
                            .attention_status()
                            .is_some_and(AgentStatus::is_actionable)
                })
                .map(|row| group.unit_key(row))
                .collect::<BTreeSet<_>>()
                .len()
        })
        .sum()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarLinkFreshness {
    Fresh,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarStallResource {
    Memory,
    Cpu,
    Io,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarStallPhase {
    Active,
    Fading,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarStallItem {
    pub resource: SidebarStallResource,
    pub percent: u8,
    pub phase: SidebarStallPhase,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceSample {
    pub human_clients: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_input_ms: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        serialize_with = "serialize_client_clocks",
        deserialize_with = "deserialize_client_clocks"
    )]
    pub client_input_ms: BTreeMap<crate::ids::MuxClientId, u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_views: Vec<crate::pane::ClientPaneView>,
    pub sampled_at_ms: u64,
}

fn serialize_client_clocks<S: serde::Serializer>(
    clocks: &BTreeMap<crate::ids::MuxClientId, u64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(clocks.iter())
}

fn deserialize_client_clocks<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<crate::ids::MuxClientId, u64>, D::Error> {
    Vec::<(crate::ids::MuxClientId, u64)>::deserialize(deserializer)
        .map(|pairs| pairs.into_iter().collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum SidebarPresence {
    Active,
    Idle { last_input_ms: u64 },
    Detached,
}

impl SidebarPresence {
    pub(crate) fn classify(sample: PresenceSample, now_ms: u64, idle_threshold_ms: u64) -> Self {
        if sample.human_clients == 0 {
            return Self::Detached;
        }
        match sample.last_input_ms {
            Some(last_input_ms) => {
                let idle_ms = now_ms.saturating_sub(last_input_ms);
                if idle_ms >= idle_threshold_ms {
                    Self::Idle { last_input_ms }
                } else {
                    Self::Active
                }
            }
            None => Self::Active,
        }
    }

    pub(crate) fn shows_badge(self) -> bool {
        matches!(self, Self::Idle { .. } | Self::Detached)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarLinkHealth {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
    pub miss_pct: u16,
    pub tier: LinkTier,
    pub freshness: SidebarLinkFreshness,
    pub sampled_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum SidebarUpload {
    Running { received: u64, total: u64 },
    Failed { reason: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_link_health_serializes_tier_as_snake_case() {
        let health = SidebarLinkHealth {
            rtt_ms: Some(230),
            miss_pct: 4,
            tier: LinkTier::Degraded,
            freshness: SidebarLinkFreshness::Fresh,
            sampled_at_ms: 1,
        };
        let json = serde_json::to_value(&health).unwrap();
        assert_eq!(json["tier"], "degraded");
        assert_eq!(
            serde_json::from_value::<SidebarLinkHealth>(json).unwrap(),
            health
        );
    }

    fn collapse_test_row(id: &str, agent: bool) -> SidebarRow {
        SidebarRow {
            checkout: None,
            id: id.to_owned(),
            name: id.to_owned(),
            pane: None,
            worktree_path: None,
            worktree_branch: None,
            channel: None,
            lane: None,
            unread: false,
            inactive: false,
            archived: false,
            attention_score: 0,
            attention_at_ms: None,
            last_activity: jiff::Timestamp::now(),
            card: if agent {
                crate::store::snapshot::RowCard::Agent(std::sync::Arc::default())
            } else {
                crate::store::snapshot::RowCard::Process(
                    crate::store::snapshot::ProcessCard::default(),
                )
            },
        }
    }

    fn collapse_test_group(rows: Vec<SidebarRow>) -> SidebarWorktreeGroup {
        SidebarWorktreeGroup {
            stalled_since: None,
            pr_stack: Default::default(),
            key: "group".to_owned(),
            label: "group".to_owned(),
            label_qualifier: None,
            branch: None,
            kind: SidebarWorktreeKind::Worktree,
            team: None,
            cohort_effort: None,
            pipeline: None,
            workflows: Vec::new(),
            status_counts: Vec::new(),
            rows: rows.into(),
            diff_added: None,
            diff_removed: None,
            commits_ahead: None,
            commits_behind: None,
            trunk: None,
            place: None,
            root_lane: false,
            inactive: Some(crate::store::snapshot::SidebarInactive::Landed),
            clean: None,
            landed: None,
            trunk_sync: None,
            pr_state: None,
            pr_queue: None,
            pr_conflicting: false,
            ci: None,
            pr_number: None,
            pr_url: None,
        }
    }

    #[test]
    fn inactive_groups_collapse_with_any_agent() {
        assert!(collapse_test_group(vec![collapse_test_row("solo", true)]).collapses());
        assert!(
            !collapse_test_group(vec![
                collapse_test_row("shell-one", false),
                collapse_test_row("shell-two", false),
            ])
            .collapses()
        );
        assert!(
            collapse_test_group(vec![
                collapse_test_row("agent", true),
                collapse_test_row("shell-one", false),
                collapse_test_row("shell-two", false),
            ])
            .collapses()
        );
        assert!(
            collapse_test_group(vec![
                collapse_test_row("agent-one", true),
                collapse_test_row("agent-two", true),
                collapse_test_row("shell", false),
            ])
            .collapses()
        );
    }

    #[test]
    fn shows_merged_glyph_matches_trunk_or_pr_merged() {
        let base = collapse_test_group(vec![]);
        let cases = [
            (Some(true), Some(WorktreeTrunkSync::Pristine), None, false),
            (Some(true), Some(WorktreeTrunkSync::Diverged), None, false),
            (
                Some(true),
                Some(WorktreeTrunkSync::Pristine),
                Some(WorktreePrState::Closed),
                false,
            ),
            (
                Some(true),
                Some(WorktreeTrunkSync::Pristine),
                Some(WorktreePrState::Open),
                false,
            ),
            (Some(false), Some(WorktreeTrunkSync::Merged), None, true),
            (
                None,
                Some(WorktreeTrunkSync::Diverged),
                Some(WorktreePrState::Merged),
                true,
            ),
            (
                Some(true),
                Some(WorktreeTrunkSync::Merged),
                Some(WorktreePrState::Merged),
                true,
            ),
        ];
        for (landed, trunk_sync, pr_state, expected) in cases {
            let mut group = base.clone();
            group.landed = landed;
            group.trunk_sync = trunk_sync;
            group.pr_state = pr_state;
            assert_eq!(
                group.shows_merged_glyph(),
                expected,
                "landed={landed:?} trunk_sync={trunk_sync:?} pr_state={pr_state:?}"
            );
        }
    }

    #[test]
    fn worktree_group_without_cohort_effort_stays_serde_compatible() {
        let group = collapse_test_group(vec![
            collapse_test_row("agent-one", true),
            collapse_test_row("agent-two", true),
        ]);
        let mut value = serde_json::to_value(&group).unwrap();
        value.as_object_mut().unwrap().remove("cohort_effort");

        let decoded: SidebarWorktreeGroup = serde_json::from_value(value).unwrap();

        assert_eq!(decoded.cohort_effort, None);
    }

    #[test]
    fn worktree_conflict_is_optional_and_only_serialized_when_true() {
        let mut group = collapse_test_group(Vec::new());
        let mut absent = serde_json::to_value(&group).unwrap();
        let serialized_false = absent.get("pr_conflicting").cloned();
        absent.as_object_mut().unwrap().remove("pr_conflicting");
        let legacy = serde_json::from_value::<SidebarWorktreeGroup>(absent)
            .map(|group| group.pr_conflicting)
            .map_err(|error| error.to_string());
        group.pr_conflicting = true;
        let present = serde_json::to_value(group).unwrap();
        assert_eq!(
            (serialized_false, legacy, present["pr_conflicting"].clone()),
            (None, Ok(false), serde_json::json!(true))
        );
    }

    #[test]
    fn cohort_effort_without_seats_stays_serde_compatible() {
        let mut value = serde_json::to_value(SidebarCohortEffort {
            cost_usd: Some(1.0),
            ..SidebarCohortEffort::default()
        })
        .unwrap();
        value.as_object_mut().unwrap().remove("seats");

        let decoded: SidebarCohortEffort = serde_json::from_value(value).unwrap();

        assert!(decoded.seats.is_empty());
        assert_eq!(decoded.cost_usd, Some(1.0));
    }

    #[test]
    fn worktree_group_without_pipeline_stays_serde_compatible() {
        let group = collapse_test_group(Vec::new());
        let mut value = serde_json::to_value(&group).unwrap();
        assert!(value.get("pipeline").is_none());
        value.as_object_mut().unwrap().remove("pipeline");
        let decoded: SidebarWorktreeGroup = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.pipeline, None);
    }

    fn pipeline(stage: &str) -> SidebarPipeline {
        SidebarPipeline {
            stages: vec!["Plan".to_owned(), "Implement".to_owned()],
            stage: stage.to_owned(),
            owner: Some("coder".to_owned()),
            started_at: Some(jiff::Timestamp::from_second(100).unwrap()),
            stage_started_at: Some(jiff::Timestamp::from_second(120).unwrap()),
            stage_prior_secs: 0,
            visited: BTreeSet::new(),
            done_at: None,
        }
    }

    #[test]
    fn pipeline_position_follows_the_board_stage() {
        assert_eq!(pipeline("Plan").position(), PipelinePosition::At(0));
        assert_eq!(pipeline("Implement").position(), PipelinePosition::At(1));
        assert_eq!(pipeline("Done").position(), PipelinePosition::Done);
        assert_eq!(pipeline("Review").position(), PipelinePosition::Undeclared);
    }

    #[test]
    fn pipeline_span_uses_the_stage_start_and_stops_at_done() {
        let now = jiff::Timestamp::from_second(200).unwrap();
        let mut run = pipeline("Implement");
        assert_eq!(run.span_secs(now), Some(80));
        run.done_at = Some(jiff::Timestamp::from_second(150).unwrap());
        assert_eq!(run.span_secs(now), Some(80));
        run.started_at = None;
        assert_eq!(run.span_secs(now), Some(80));
        run.started_at = Some(jiff::Timestamp::from_second(100).unwrap());
        run.stage = "Done".to_owned();
        assert_eq!(run.span_secs(now), None);
        assert_eq!(run.total_secs(now), Some(50));
        run.stage_started_at = None;
        assert_eq!(run.total_secs(now), Some(50));
        run.done_at = Some(jiff::Timestamp::from_second(250).unwrap());
        assert_eq!(run.total_secs(now), Some(100));
        run.done_at = Some(jiff::Timestamp::from_second(99).unwrap());
        assert_eq!(run.total_secs(now), None);
        run.done_at = None;
        assert_eq!(run.total_secs(now), None);
        run.done_at = Some(now);
        run.started_at = Some(jiff::Timestamp::from_second(201).unwrap());
        assert_eq!(run.total_secs(now), None);
        run.started_at = Some(jiff::Timestamp::new(199, 500_000_000).unwrap());
        assert_eq!(run.total_secs(now), Some(0));
        run.started_at = None;
        assert_eq!(run.total_secs(now), None);
        run.stage = "Implement".to_owned();
        run.stage_started_at = Some(jiff::Timestamp::from_second(201).unwrap());
        assert_eq!(run.span_secs(now), None);
        run.stage_started_at = Some(jiff::Timestamp::new(199, 500_000_000).unwrap());
        assert_eq!(run.span_secs(now), Some(0));
        run.stage_started_at = None;
        assert_eq!(run.span_secs(now), None);
    }

    #[test]
    fn pipeline_span_accumulates_closed_visits_only_with_an_open_visit() {
        let now = jiff::Timestamp::from_second(200).unwrap();
        let mut run = pipeline("Implement");
        run.stage_prior_secs = 60;
        assert_eq!(run.span_secs(now), Some(140));
        run.stage_started_at = Some(jiff::Timestamp::from_second(201).unwrap());
        assert_eq!(run.span_secs(now), None);
        run.stage_started_at = None;
        assert_eq!(run.span_secs(now), None);
        run.stage_started_at = Some(now);
        run.stage = "Done".to_owned();
        assert_eq!(run.span_secs(now), None);
    }

    #[test]
    fn pipeline_reads_older_cache_without_visit_fields() {
        let mut value = serde_json::to_value(pipeline("Implement")).unwrap();
        value.as_object_mut().unwrap().remove("stage_prior_secs");
        value.as_object_mut().unwrap().remove("visited");
        let decoded = serde_json::from_value::<SidebarPipeline>(value);
        assert!(decoded.is_ok(), "{decoded:?}");
        let decoded = decoded.unwrap();
        assert_eq!(decoded.stage_prior_secs, 0);
        assert!(decoded.visited.is_empty());
        let encoded = serde_json::to_value(decoded).unwrap();
        assert_eq!(encoded["stage_prior_secs"], 0);
        assert!(encoded.get("visited").is_none());
    }

    #[test]
    fn pipeline_total_runs_to_now_without_a_stage_stamp() {
        let now = jiff::Timestamp::from_second(200).unwrap();
        let mut run = pipeline("Implement");
        assert_eq!(run.total_secs(now), Some(100));
        run.stage_started_at = None;
        assert_eq!(run.total_secs(now), Some(100));
        run.done_at = Some(jiff::Timestamp::from_second(150).unwrap());
        assert_eq!(run.total_secs(now), Some(100));
        run.started_at = Some(jiff::Timestamp::from_second(201).unwrap());
        assert_eq!(run.total_secs(now), None);
        run.started_at = None;
        assert_eq!(run.total_secs(now), None);
    }

    #[test]
    fn cohort_team_tolerates_strays_and_rejects_conflicts() {
        assert_eq!(cohort_team([Some("forge")]), Some("forge"));
        assert_eq!(
            cohort_team([Some("forge"), None, Some(""), Some("forge")]),
            Some("forge")
        );
        assert_eq!(cohort_team([Some("forge"), Some("docs")]), None);
        assert_eq!(cohort_team([None, Some("")]), None);
    }

    #[test]
    fn group_row_value_state_counts_cohort_seat_cost_only_when_collapsed() {
        use crate::agents::{CardValue, ValueState};

        let now = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        let row = collapse_test_row("agent-one", true);
        let mut seats = BTreeMap::new();
        seats.insert(
            row.id.clone(),
            SidebarSeatEffort {
                cost_usd: Some(0.45),
                tokens: Default::default(),
            },
        );
        let mut group = collapse_test_group(vec![row]);
        group.cohort_effort = Some(SidebarCohortEffort {
            cost_usd: Some(0.45),
            tokens: Default::default(),
            seats,
        });
        assert!(group.collapses());
        assert_eq!(group.row_cost_usd(&group.rows[0]), Some(0.45));
        assert_eq!(
            group.row_value_state(&group.rows[0], CardValue::Cost, now),
            ValueState::Reported
        );
        assert_eq!(
            group.rows[0].value_state(CardValue::Cost, now),
            ValueState::Pending
        );

        group.inactive = None;
        assert!(!group.collapses());
        assert_eq!(group.row_cost_usd(&group.rows[0]), None);
        assert_eq!(
            group.row_value_state(&group.rows[0], CardValue::Cost, now),
            ValueState::Pending
        );
    }

    #[test]
    fn group_team_serializes_only_when_present() {
        let mut group = collapse_test_group(Vec::new());
        let without = serde_json::to_value(&group).unwrap();
        assert!(without.get("team").is_none());

        group.team = Some("forge".to_owned());
        let with = serde_json::to_value(&group).unwrap();
        assert_eq!(with["team"], "forge");
    }

    #[test]
    fn presence_classifies_detached_active_idle_boundary_and_unknown_idle() {
        let now = 1_700_000_000_000;
        let threshold_ms = 15 * 60 * 1_000;
        let idle_sample = PresenceSample {
            client_input_ms: Default::default(),
            client_views: Vec::new(),
            human_clients: 1,
            last_input_ms: Some(now - threshold_ms),
            sampled_at_ms: now,
        };
        assert_eq!(
            SidebarPresence::classify(idle_sample.clone(), now, threshold_ms),
            SidebarPresence::classify(idle_sample, now + 60_000, threshold_ms),
            "idle presence content must stay stable as the snapshot clock advances",
        );

        assert_eq!(
            SidebarPresence::classify(
                PresenceSample {
                    human_clients: 0,
                    client_input_ms: Default::default(),
                    client_views: Vec::new(),
                    last_input_ms: Some(now),
                    sampled_at_ms: now,
                },
                now,
                threshold_ms,
            ),
            SidebarPresence::Detached
        );
        assert_eq!(
            SidebarPresence::classify(
                PresenceSample {
                    human_clients: 1,
                    last_input_ms: Some(now - threshold_ms + 1),
                    client_input_ms: Default::default(),
                    client_views: Vec::new(),
                    sampled_at_ms: now,
                },
                now,
                threshold_ms,
            ),
            SidebarPresence::Active,
        );
        assert_eq!(
            SidebarPresence::classify(
                PresenceSample {
                    human_clients: 1,
                    last_input_ms: Some(now - threshold_ms),
                    sampled_at_ms: now,
                    client_input_ms: Default::default(),
                    client_views: Vec::new(),
                },
                now,
                threshold_ms,
            ),
            SidebarPresence::Idle {
                last_input_ms: now - threshold_ms,
            },
        );
        assert_eq!(
            SidebarPresence::classify(
                PresenceSample {
                    human_clients: 1,
                    last_input_ms: None,
                    client_input_ms: Default::default(),
                    client_views: Vec::new(),
                    sampled_at_ms: now,
                },
                now,
                threshold_ms,
            ),
            SidebarPresence::Active,
        );
        assert_eq!(
            SidebarPresence::classify(
                PresenceSample {
                    human_clients: 1,
                    last_input_ms: Some(now - threshold_ms),
                    sampled_at_ms: now - 10_000,
                    client_input_ms: Default::default(),
                    client_views: Vec::new(),
                },
                now + 5_000,
                threshold_ms,
            ),
            SidebarPresence::Idle {
                last_input_ms: now - threshold_ms,
            },
        );
    }
}
