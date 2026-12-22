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

/// The card's displayed idle origin, or real activity for a rowless child.
pub fn agent_idle_since(agent: &AgentState, row: Option<&SidebarRow>) -> jiff::Timestamp {
    row.map_or_else(|| agent.effective_last_activity(), SidebarRow::idle_since)
}

/// The displayed status and phase: card first, then child, then rowless demotion.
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

/// An actionable card, shared by the agent and team command scenes.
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

pub fn inbox_key(row: &SidebarRow, needs: Option<&NeedsYou>, ordinal: usize) -> InboxKey {
    if let Some(status) = row
        .attention_status()
        .filter(|status| status.is_actionable())
    {
        return InboxKey {
            tier: InboxTier::NeedsYou,
            status_rank: u8::from(status != AgentStatus::Waiting),
            since: Some(needs.map_or(row.last_activity, |needs| needs.since)),
            ordinal,
        };
    }
    if row.unread {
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

/// Project attention using the sidebar's displayed status (including waiting-subagent
/// projection), native-failure lift, and rowless demotion. A launched child without a
/// card of its own reads its nested `child` card, as its status does.
pub fn needs_you(
    agent: &crate::agents::AgentState,
    row: Option<&SidebarRow>,
    child: Option<&SidebarSubAgent>,
    demotion: &crate::agents::ParkDemotion,
    now: jiff::Timestamp,
) -> Option<NeedsYou> {
    use crate::store::snapshot::row::{AgentCard, CardDescription};

    let status = row
        .and_then(SidebarRow::attention_status)
        .unwrap_or_else(|| card_status(agent, row, child, demotion, now).0);
    if !status.is_attention() {
        return None;
    }
    let fallback;
    let card = match row.and_then(SidebarRow::as_agent) {
        Some(card) => card,
        None => {
            let (status, phase) = card_status(agent, row, child, demotion, now);
            let child_label = child
                .filter(|child| child.status == AgentStatus::Waiting)
                .and_then(|child| child.turn_error_label.clone());
            let mut card = AgentCard::from_agent(agent, now);
            card.status = status;
            card.phase = phase;
            // A waiting nested line's label is its reason (the no-request sentence).
            card.turn_error_label = child_label.clone().or_else(|| {
                agent
                    .displayed_turn_error(now)
                    .and_then(|(_, error)| error.label.clone())
            });
            // A live launched child lifted to Waiting by its raised ask carries no
            // sidebar row of its own, so mirror project_display's ask detail and clock.
            let (rest_status, rest_phase) = agent.rowless_status(demotion, now);
            if status == AgentStatus::Waiting
                && card.ask_detail.is_none()
                && child_label.is_none()
                && agent.attention_ask(now).is_none()
                && agent.ended_at.is_none()
                && let Some(ask) = crate::agents::state::raised_ask_lifts(
                    rest_status,
                    rest_phase,
                    agent.raised_ask.as_ref(),
                )
            {
                card.ask_detail = ask.detail();
                card.turn_error_label = None;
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

/// Starts held by one cause needing a fix, with the oldest start's reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThrottleNotice {
    pub kind: crate::ids::HoldKind,
    pub reason: String,
    pub count: usize,
}

/// One configured time-windowed dollar cap and its current metered state.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DailyBudgetView {
    pub cap_usd: f64,
    pub spend_usd: f64,
    pub parked: bool,
}

/// The reset-credit marker's answer: who redeems the banked credits, and
/// whether now is a good time. RimZ redeems where the provider supports
/// automatic redemption at the login's `gain` or `paced` auto-redeem level; the
/// credits are the user's everywhere else, judged by the same rule as at `paced`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedeemForecast {
    /// The user's to redeem, and nothing to do now.
    Manual,
    /// RimZ redeems: a credit would be spent if the longest window ran dry
    /// now, or no natural reset is known to wait for.
    Armed,
    /// RimZ redeems, and nothing would fire: paid credit comes first or the
    /// natural reset is near. Firm until that reset only when it is nearer than
    /// the login's `min_gain` and the nearest credit outlives it by a day.
    Holding,
    /// The user's: the longest window has under a tenth left, and a credit
    /// would be worth redeeming once it runs dry.
    Soon,
    /// The user's: a window is dry and redeeming a credit now is worth it, or
    /// the credit a redemption would spend expires within a day.
    Now,
    /// `Now`, while an agent on this login is stopped on a provider limit.
    NowWaiting,
}

/// Remote-control badge for this provider: hidden, shown green/red by
/// managed-server health, or muted when the user started this room without it
/// (the `⇅ rc` flag).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteControlBadge {
    #[default]
    Hidden,
    Healthy,
    Down,
    OffForRun,
}

/// A provider's raw plan tier and optional display name, from one reading.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderPlan {
    pub tier: String,
    pub name: Option<String>,
}

/// One login's aggregate dashboard block, pinned to the sidebar bottom. Pi
/// carries alternate backing credentials inside the block; the renderer picks
/// their plan and budgets while spend and tokens stay whole-login.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarProviderPanel {
    pub kind: String,
    #[serde(default, skip_serializing_if = "crate::ids::LoginName::is_default")]
    pub account: crate::ids::LoginName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    /// Account cache identity selected by the adapter for this panel.
    #[serde(default, skip_serializing_if = "ProviderAccountScope::is_kind_wide")]
    pub account_scope: ProviderAccountScope,
    #[serde(default)]
    pub entitlement: Entitlement,
    /// Opaque account fingerprint whose live windows this panel represents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    /// Theme-resolved product title; named accounts append ` · label`, falling
    /// back to the account name when no valid display label is set.
    pub product_name: String,
    /// Multi-line ASCII emblem, painted brand-colored at the block's left.
    pub art: Vec<String>,
    /// Tinted emblem runs painted over the brand tone; empty for one-tone art.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub art_tints: Vec<crate::agents::EmblemTint>,
    /// 256-color index for the emblem.
    pub color: u8,
    /// Truecolor brand tone for renderers using RGB depth. Older snapshots may
    /// omit it; renderers fall back to `color`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_rgb: Option<(u8, u8, u8)>,
    /// Palette role for brand tones linked to the active theme palette.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_role: Option<PaletteRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Raw plan reading; labels are derived through the adapter's vocabulary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<ProviderPlan>,
    /// Whether the account is metered by rate-limit windows.
    pub metered: bool,
    /// No backing credential is known yet; show neither plan nor budget bars.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub undecided: bool,
    /// Whether this login has a substantive probed signed-in account record
    /// (not merely a live session or a logged-out CLI version stub).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub logged_in: bool,
    /// Other reported backing credentials, with shared stats and no nesting. A
    /// write to the panel after the fold goes through `for_each_credential_mut`,
    /// so the alternates keep the shared fields equal to the top level's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternates: Vec<SidebarProviderPanel>,
    /// Visibility and managed-server health for the `⇅ rc` flag.
    #[serde(default)]
    pub remote_control: RemoteControlBadge,
    /// Currently bound, identity-bearing root panes for this provider. This is
    /// live room state and remains separate from historical transcript spend.
    #[serde(default)]
    pub active_sessions: u32,
    /// JSONL-computed headline / week / month / trailing-year spend and tokens
    /// for this provider, summed across all of its sessions' transcript history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spending: Option<Arc<SpendTally>>,
    /// Configured provider-login local-day dollar cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub day_budget: Option<DailyBudgetView>,
    /// Counting provider-login UTC-calendar-month dollar cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub month_budget: Option<DailyBudgetView>,
    /// Paid usage beyond subscription windows: provider extra credits or
    /// API-key spend against a monthly budget or optional display ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_credits: Option<ExtraCredits>,
    /// Banked rate-limit reset credits, shown as a compact header marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCredits>,
    /// Currency-tagged prepaid wallet balances reported by the provider, kept
    /// apart from USD [`extra_credits`](Self::extra_credits).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<Vec<WalletBalance>>,
    /// The reset-credit marker's answer (see [`RedeemForecast`]). `None`
    /// without reset credits, and on alternates and scoped credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redeem_forecast: Option<RedeemForecast>,
    /// Descriptor-declared budget-window labels, painted as placeholder tracks
    /// while a metered account has no window readings yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub window_placeholders: Vec<String>,
    /// The account-scoped budget windows, ordered short→long by duration.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<RateLimitWindow>,
}

impl SidebarProviderPanel {
    /// The brand plan label, preferring the provider's display name when known.
    pub fn plan_label(&self) -> Option<String> {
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

    /// A known API-key credential, whose credits RimZ projects from spend. An
    /// undecided panel is unmetered too, but backs no known credential.
    pub(crate) fn is_api_key(&self) -> bool {
        !self.metered && !self.undecided
    }

    /// Whether this panel backs a decided, signed-in unmetered account whose
    /// adapter opts into direct usage reads (such as prepaid wallet balances).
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
    /// A cooperation lane. A listed checkout whose marker names the lane
    /// supplies its place and git story; a plain lane leads with `#`.
    Channel,
    /// A group root with a git story: a repo room's worktree checkout or a
    /// git-backed row's own resolved worktree.
    Worktree,
    /// A non-repo room's own place, including subfolders with no deeper git root.
    Root,
    /// The catch-all for rows with no channel, known place, or pathless branch.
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

/// Where an open pull request stands with its forge's merge queue.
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
    /// Declared stages, excluding Done.
    pub stages: Vec<String>,
    pub stage: String,
    pub owner: Option<String>,
    pub started_at: Option<jiff::Timestamp>,
    /// Start of the open visit to the board stage; absent when the ledger's open stage differs.
    pub stage_started_at: Option<jiff::Timestamp>,
    #[serde(default)]
    pub stage_prior_secs: u64,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub visited: BTreeSet<String>,
    pub done_at: Option<jiff::Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelinePosition {
    At(usize),
    Done,
    Undeclared,
}

impl SidebarPipeline {
    pub fn position(&self) -> PipelinePosition {
        if self.stage == crate::config::DONE_STAGE {
            return PipelinePosition::Done;
        }
        self.stages
            .iter()
            .position(|stage| stage == &self.stage)
            .map_or(PipelinePosition::Undeclared, PipelinePosition::At)
    }

    /// Accumulated time in the current stage; `None` without an open visit or at `Done`.
    pub fn span_secs(&self, now: jiff::Timestamp) -> Option<u64> {
        if self.position() == PipelinePosition::Done {
            return None;
        }
        let start = self.stage_started_at?;
        if start > now {
            return None;
        }
        Some(self.stage_prior_secs + u64::try_from(now.duration_since(start).as_secs()).ok()?)
    }

    pub fn total_secs(&self, now: jiff::Timestamp) -> Option<u64> {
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

    pub fn clock_running(&self) -> bool {
        (self.stage_started_at.is_some() || self.started_at.is_some())
            && self.position() != PipelinePosition::Done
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

/// Landedness retained only while a group belongs to the inactive fold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarInactive {
    Landed,
    Unlanded,
}

/// A live workflow run's sidebar line; an ended run has none.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidebarWorkflow {
    pub run: crate::ids::WorkflowRunId,
    pub workflow: String,
    pub scope_path: String,
    /// The step the line names: the one that waits on the user, else the oldest open step.
    pub step: Option<SidebarWorkflowStep>,
    /// How many steps are open.
    pub open: usize,
    pub created_at: jiff::Timestamp,
    /// The named step's agent, whose row the line follows.
    pub agent: Option<(crate::ids::AgentKind, crate::ids::AgentSessionId)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarWorkflowStep {
    pub summary: String,
    /// What the step waits on, in a word.
    pub word: String,
    /// Whether the step waits on the user.
    pub asking: bool,
    pub opened: jiff::Timestamp,
}

/// The folder whose work made a group: the project root, a listed worktree,
/// or an agent's git root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarPlace {
    pub path: std::path::PathBuf,
    /// Outside the project root and not a listed worktree.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foreign: bool,
}

impl SidebarPlace {
    /// The repo-folder qualifier a foreign place adds to its group's label, unless
    /// the folder name would repeat that label.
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
    /// Dim repo-folder qualifier for a foreign place, or the shortest trailing
    /// path suffix distinguishing colliding labels; never one that repeats the
    /// label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_qualifier: Option<String>,
    /// The place's branch: the live checkout's once git facts arrive, else
    /// the one its rows reported. The header shows it beside the lane label
    /// only when the two differ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub kind: SidebarWorktreeKind,
    /// The root that made this group, independent of its rows' subfolders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<SidebarPlace>,
    /// The unique non-empty team carried by this group's team-stamped rows.
    /// Roleless processes and stray agents do not hide a cohort label; two
    /// distinct teams make the group ambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cohort_effort: Option<SidebarCohortEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<SidebarPipeline>,
    /// The group's live workflow runs, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<SidebarWorkflow>,
    /// Latest work clock of an unfinished unit projected as stuck; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_since: Option<jiff::Timestamp>,
    pub status_counts: Vec<SidebarStatusCount>,
    pub rows: std::sync::Arc<Vec<SidebarRow>>,
    /// Total insertions and deletions relative to trunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_removed: Option<u32>,
    /// Commits this worktree carries ahead of trunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits_ahead: Option<u32>,
    /// Commits trunk carries past this worktree's fork point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits_behind: Option<u32>,
    /// The resolved trunk name the diff and commit delta compare against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trunk: Option<String>,
    /// The resolved project-root group, independent of branch or label. It pins
    /// below actionable groups and never becomes inactive, even without agents.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_lane: bool,
    /// Quiet past the landed or unlanded window, with no running or attention
    /// member, no live workflow run, and no open pull request. Root-lane and
    /// external groups never fold.
    /// A renderer may defer admission while the group is viewed or the layout is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive: Option<SidebarInactive>,
    /// Whether the working tree is clean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean: Option<bool>,
    /// Whether committed content is proven landed on the resolved trunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<bool>,
    /// The semantic trunk state rendered by the group header's git cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trunk_sync: Option<WorktreeTrunkSync>,
    /// Best-effort pull-request state for this worktree's branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_state: Option<WorktreePrState>,
    /// Best-effort merge-queue state of this worktree's open pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_queue: Option<WorktreePrQueue>,
    /// The open pull request conflicts with its base at its current forge head.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pr_conflicting: bool,
    /// Best-effort CI verdict for the trunk's branch or the branch's open/merged pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<WorktreeCi>,
    /// Best-effort linked pull-request number: the forge-resolved PR for the
    /// branch, else the worktree marker's `--from-pr` provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    /// Best-effort web URL for the forge-resolved pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "PrStack::is_empty")]
    pub pr_stack: PrStack,
}

/// A work unit within one projected group; keys never merge across groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SidebarUnitKey<'a> {
    Team(&'a str),
    Solo(&'a str),
}

/// A work unit's counted buckets and their row carriers, independent of the cockpit lens.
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
    /// Pure verdict over `(attention status, is owner, row ID)`; unfinished boards without owners
    /// use the unstaged rule.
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

    pub fn buckets(&self) -> &[AgentStatus] {
        &self.buckets
    }

    pub fn carries(&self, row: &SidebarRow, bucket: AgentStatus) -> bool {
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

    /// Whether the unit's calm verdict comes from a board at Done rather than member turns.
    pub fn is_board_done(&self) -> bool {
        matches!(self.calm_carrier, CalmCarrier::All)
    }
}

impl SidebarWorktreeGroup {
    /// The branch the header draws beside the lane label: only one that differs.
    pub fn header_branch(&self) -> Option<&str> {
        super::layout::shown_branch(self.branch.as_deref(), &self.label)
    }

    /// A channel named by a listed checkout's marker, even before git facts arrive.
    pub fn worktree_backed(&self) -> bool {
        self.kind == SidebarWorktreeKind::Channel && self.place.is_some()
    }

    /// The place whose git and PR facts this group carries.
    pub fn git_checkout(&self) -> Option<&std::path::Path> {
        match self.kind {
            SidebarWorktreeKind::Worktree | SidebarWorktreeKind::Channel => {
                self.place.as_ref().map(|place| place.path.as_path())
            }
            SidebarWorktreeKind::Root | SidebarWorktreeKind::External => None,
        }
    }

    /// A live workflow run or an open pull request: what keeps a group standing
    /// once it has no rows, and what keeps any group out of the inactive fold.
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

    /// The row of `run`'s step agent.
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

    /// An inactive roster with any agent collapses behind the two-line receipt.
    /// Process-only groups stay open.
    pub fn collapses(&self) -> bool {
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

    pub fn trunk_marker(&self) -> Option<WorktreeMarker> {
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

/// The unique non-empty team in a cohort. Unstamped members are tolerated;
/// two distinct stamped teams make the cohort ambiguous.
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

/// The single highest-priority unread row: the oldest (min `last_activity`)
/// unread row that needs an *answer* (`waiting`/`failed`). The one global
/// attention lead the sidebar shimmers and snaps the viewport to — computed over
/// the whole unfiltered roster so a make-up filter never shifts it, mirroring
/// the `␣` triage head (oldest actionable first). `None` when nothing unread
/// needs an answer. The single home for the lead-unread rule; the renderer's
/// `lead_unread` and the viewport's unread-focus snap both read it.
pub fn lead_unread_row(groups: &[SidebarWorktreeGroup]) -> Option<&SidebarRow> {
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

/// Triage tier for the `space`/`n` inbox walk. The jump banner count, the inbox
/// walk, and the lead unread row all read this vocabulary: unread rows that need
/// one look first, then read actionable rows, oldest activity first within each.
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

/// Units the jump banner counts: at least one unread member needs an answer,
/// matching [`lead_unread_row`]'s row predicate.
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

/// Machine resources in footer order within each stall phase.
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

/// One classified machine stall, with the current ten-second whole percent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarStallItem {
    pub resource: SidebarStallResource,
    pub percent: u8,
    pub phase: SidebarStallPhase,
}

/// The producer's raw client-presence sample, classified into
/// [`SidebarPresence`] at enrich time against the configured idle window.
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
    /// Typing-viewer pairs from the same read as the input clocks; topology stays in the frame.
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
    /// Classify client presence from the producer's mux sample against the
    /// reader's clock. With no known input clock, an attached client on either
    /// backend reads active until input supplies a clock or the client detaches.
    pub fn classify(sample: PresenceSample, now_ms: u64, idle_threshold_ms: u64) -> Self {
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

    pub fn shows_badge(self) -> bool {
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

/// The room's paste upload, folded from the receiver's live upload lane.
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
    fn pipeline_clock_runs_only_with_a_start_outside_done() {
        assert!(pipeline("Implement").clock_running());
        assert!(pipeline("Review").clock_running());
        assert!(!pipeline("Done").clock_running());
        let mut run = pipeline("Plan");
        run.started_at = None;
        assert!(run.clock_running());
        run.started_at = Some(jiff::Timestamp::UNIX_EPOCH);
        run.stage_started_at = None;
        assert!(run.clock_running());
        run.started_at = None;
        assert!(!run.clock_running());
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
