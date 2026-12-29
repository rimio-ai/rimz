use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agent_activity::{ToolRepeat, ToolUse};
use crate::ids::{AgentKind, AgentSessionId, AskId, LoginKey, LoginName, MessageId};
use crate::pane::{PaneRef, RuntimeOwner};

use super::background::{BackgroundScript, BackgroundShell, BackgroundShellReport};
use super::context::reading::{
    ContextFill, JoinedContextReading, RetiredReading, RetiredReadings, join_context_readings,
};
use super::context::{
    AgentContext, AgentTurnError, SignIn, TurnErrorClass, TurnSettle, TurnSettleOutcome,
};
use super::hook_types::HookOutput;
use super::lifecycle::{
    self, AskKind, LifecycleSignal, LifecycleState, PingEdge, PriorTurnIds, Transition,
    TransitionKind, TurnPhase,
};
use super::observation::{AgentLifecycleObservation, AgentUsageSummary};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenAsk {
    pub id: AskId,
    #[serde(flatten, with = "crate::agents::lifecycle::durable_ask_kind")]
    pub kind: AskKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub extra_questions: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_mode: Option<crate::agents::PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_tool: Option<ToolUse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_excerpt: Option<String>,
    pub since: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedAsk {
    pub id: AskId,
    pub detail: String,
    pub native_key: String,
    pub since: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RaisedAskState {
    Armed,
    Open,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaisedAsk {
    pub ask_id: AskId,
    pub state: RaisedAskState,
    pub raised_at: Timestamp,
    pub basis_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<String>,
}

impl RaisedAsk {
    pub fn since(&self) -> Timestamp {
        self.opened_at.unwrap_or(self.raised_at)
    }

    pub fn detail(&self) -> Option<String> {
        if let Some(brief) = self.brief.as_deref() {
            return single_line_prefix(brief, 160);
        }
        let text = self.text.as_deref()?;
        let question = question_sentence(text);
        let line = if question.ends_with('?') {
            question
        } else {
            text.lines().find(|line| !line.trim().is_empty())?
        };
        single_line_prefix(line, 160)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAlert {
    pub text: String,
    pub raised_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_by: Option<String>,
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskDelivery {
    Blocking,
    Async,
    Raised,
}

impl AskDelivery {
    pub fn label(self) -> &'static str {
        match self {
            Self::Blocking => "blocking",
            Self::Async => "async",
            Self::Raised => "raised",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetWindow {
    Session,
    Turn,
    Day,
    Month,
}

impl BudgetWindow {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Turn => "turn",
            Self::Day => "day",
            Self::Month => "month",
        }
    }

    pub(crate) fn fmt_spend(self, spend_usd: f64, cap_usd: f64) -> String {
        let suffix = match self {
            BudgetWindow::Session => "",
            BudgetWindow::Turn => "/turn",
            BudgetWindow::Day => "/day",
            BudgetWindow::Month => "/month",
        };
        format!("${spend_usd:.2} of ${cap_usd:.2}{suffix}")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetScope {
    #[default]
    Agent,
    Turn,
    Fleet,
    Account,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BudgetPark {
    pub cap_usd: f64,
    pub spend_usd: f64,
    pub window: BudgetWindow,
    pub at: Timestamp,
    #[serde(default)]
    pub scope: BudgetScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<Timestamp>,
    #[serde(skip)]
    pub reset_window: Option<BudgetWindow>,
}

impl BudgetPark {
    fn summary(&self) -> String {
        self.window.fmt_spend(self.spend_usd, self.cap_usd)
    }

    pub fn label(&self) -> String {
        let prefix = match self.scope {
            BudgetScope::Agent => "budget".to_owned(),
            BudgetScope::Turn => "turn budget".to_owned(),
            BudgetScope::Fleet => "fleet budget".to_owned(),
            BudgetScope::Account => format!(
                "{} account budget",
                self.account_kind
                    .as_ref()
                    .map_or("provider", AgentKind::as_str)
            ),
        };
        format!("{prefix}: {}", self.summary())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleStop {
    pub after_secs: u64,
    pub requested_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingIdleStop {
    #[serde(flatten)]
    pub stop: IdleStop,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<Timestamp>,
}

impl PendingIdleStop {
    pub fn label(&self, now: Timestamp) -> String {
        let after = crate::utils::time::format_duration_compact(std::time::Duration::from_secs(
            self.stop.after_secs,
        ));
        let clock = match self.due_at {
            None => String::new(),
            Some(due) if due <= now => ", due".to_owned(),
            Some(due) => {
                let minutes = (due.duration_since(now).as_secs() as u64).div_ceil(60);
                format!(", in {}", crate::theme::fmt::duration_label(minutes))
            }
        };
        format!("after {after} idle{clock}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWait {
    pub name: String,
    pub trigger: PendingWaitTrigger,
    pub armed_at: Option<Timestamp>,
    pub class: PendingWaitClass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingWaitClass {
    Working,
    Sleeping,
    Inert,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PendingWaitTrigger {
    Subagent {
        active_at: Timestamp,
        #[serde(default)]
        target: Option<PendingWaitTarget>,
        #[serde(default)]
        deadline_at: Option<Timestamp>,
        #[serde(default)]
        settled: Option<String>,
    },
    Team {
        #[serde(default)]
        stage: Option<String>,
    },
    Workflow {
        workflow: String,
    },
    Timer {
        due: Timestamp,
        #[serde(default)]
        delay: Option<String>,
    },
    Command {
        command: String,
        #[serde(default)]
        label: Option<String>,
    },
    Signal {
        selector: String,
    },
    Condition {
        when: String,
        hold: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWaitTarget {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
}

impl PendingWait {
    pub fn label(&self, now: Timestamp) -> String {
        let headline = self.trigger.headline(now);
        match &self.trigger {
            PendingWaitTrigger::Subagent { .. } => format!("wakes when {} reports", self.name),
            PendingWaitTrigger::Team { .. } => format!("wakes when {} reaches Done", self.name),
            PendingWaitTrigger::Workflow { workflow } => {
                format!("wakes when workflow {workflow} ends")
            }
            PendingWaitTrigger::Timer { due, .. } if *due <= now => "wakes now".to_owned(),
            PendingWaitTrigger::Timer { .. } => format!("wakes {headline}"),
            PendingWaitTrigger::Command { .. } => {
                format!("wakes after {}", self.trigger.detail().unwrap_or_default())
            }
            PendingWaitTrigger::Signal { .. } => format!("wakes on {headline}"),
            PendingWaitTrigger::Condition { .. } => format!("wakes when {headline}"),
        }
    }
}

impl PendingWaitTrigger {
    pub(crate) fn verb(&self) -> Option<&'static str> {
        match self {
            Self::Command { .. } => Some("shell"),
            Self::Timer { .. } | Self::Signal { .. } | Self::Condition { .. } => Some("watch"),
            Self::Subagent { .. } | Self::Team { .. } | Self::Workflow { .. } => None,
        }
    }

    pub(crate) fn kind_word(&self) -> &'static str {
        match self {
            Self::Subagent { .. } => "subagent",
            Self::Team { .. } => "team",
            Self::Workflow { .. } => "workflow",
            Self::Timer { .. } => "timer",
            Self::Command { .. } => "shell",
            Self::Signal { .. } => "signal",
            Self::Condition { .. } => "when",
        }
    }

    pub(crate) fn headline(&self, now: Timestamp) -> String {
        use crate::theme::fmt::duration_label;

        match self {
            Self::Subagent {
                active_at, settled, ..
            } => settled.as_ref().map_or_else(
                || {
                    format!(
                        "active {} ago",
                        crate::utils::time::format_duration_coarse(
                            now.duration_since(*active_at).as_secs()
                        )
                    )
                },
                |status| format!("{status}, report pending"),
            ),
            Self::Team { stage } => format!("stage {}", stage.as_deref().unwrap_or("unknown")),
            Self::Workflow { workflow } => workflow.clone(),
            Self::Timer { due, .. } => {
                if *due <= now {
                    "due".to_owned()
                } else {
                    let minutes = (due.duration_since(now).as_secs() as u64)
                        .div_ceil(60)
                        .max(1);
                    format!("in {}", duration_label(minutes))
                }
            }
            Self::Command { command, label } => label
                .clone()
                .unwrap_or_else(|| crate::proc::command::program_label(command)),
            Self::Signal { selector, .. } => selector.clone(),
            Self::Condition { when, hold } => match hold {
                Some(hold) => format!("{when}, for {hold}"),
                None => when.clone(),
            },
        }
    }

    pub(crate) fn detail(&self) -> Option<String> {
        match self {
            Self::Command { command, .. } => {
                single_line_description(&crate::proc::command::command_program_basename(command))
            }
            _ => None,
        }
    }
}

pub const ATTENTION_AGE_CEILING_SECS: i64 = 3_600;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hibernation {
    pub since: Timestamp,
    pub reclaimed_bytes: u64,
    #[serde(default)]
    pub wake_error: Option<String>,
    #[serde(default)]
    pub next_wake_at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeRetry {
    pub refusals: u32,
    pub next_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartOrder {
    pub ordered_at: Timestamp,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tried: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<crate::ids::LoginName>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_session: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_continue: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<crate::ids::RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abandons_run: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unbriefed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Running,
    Waiting,
    Idle,
    Success,
    Failed,
    Paused,
    Sleeping,
}

impl AgentStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Idle => "idle",
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Paused => "paused",
            Self::Sleeping => "sleeping",
        }
    }

    pub fn is_attention(self) -> bool {
        matches!(self, Self::Waiting | Self::Failed | Self::Paused)
    }

    pub fn is_actionable(self) -> bool {
        matches!(self, Self::Waiting | Self::Failed)
    }

    pub fn needs_a_look(self) -> bool {
        self.is_attention() || matches!(self, Self::Success)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnCompletion {
    Open,
    Completed,
    Failed,
}

impl TurnCompletion {
    pub fn of(status: AgentStatus, turn_started_at: Option<Timestamp>) -> Self {
        match status {
            AgentStatus::Failed => Self::Failed,
            AgentStatus::Idle | AgentStatus::Success if turn_started_at.is_some() => {
                Self::Completed
            }
            AgentStatus::Idle
            | AgentStatus::Success
            | AgentStatus::Sleeping
            | AgentStatus::Running
            | AgentStatus::Waiting
            | AgentStatus::Paused => Self::Open,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSeverity {
    Calm,
    Yellow,
    Amber,
    Red,
}

impl ContextSeverity {
    pub fn classify(
        percent: u8,
        used_tokens: Option<u64>,
        bands: &crate::config::ContextMeterConfig,
    ) -> Self {
        let percent = percent.min(100);
        let tokens = used_tokens.unwrap_or(0);
        let reaches = |band: &crate::config::ContextBand| -> bool {
            percent >= band.percent || tokens >= band.tokens
        };
        if reaches(&bands.red) {
            Self::Red
        } else if reaches(&bands.amber) {
            Self::Amber
        } else if reaches(&bands.green) {
            Self::Yellow
        } else {
            Self::Calm
        }
    }
}

fn is_stalled(
    status: AgentStatus,
    last_activity: Timestamp,
    now: Timestamp,
    stalled_after_secs: u32,
) -> bool {
    status == AgentStatus::Running
        && now.duration_since(last_activity).as_secs() >= i64::from(stalled_after_secs)
}

fn unrequested_turn_alert(
    agent: &AgentState,
    status: AgentStatus,
    now: Timestamp,
    no_request_after_secs: u32,
) -> Option<Timestamp> {
    if status != AgentStatus::Running || agent.is_provider_subagent() {
        return None;
    }
    let opened = agent
        .turn_started_at
        .filter(|_| records_request_starts(agent))?;
    let raised_at = opened + std::time::Duration::from_secs(u64::from(no_request_after_secs));
    let since_open = |at: Option<Timestamp>| at.is_some_and(|at| at >= opened);
    let progressed = open_turn_request(agent).is_some()
        || since_open(agent.last_tool_at)
        || since_open(agent.compacting_since)
        || since_open(agent.compacted_at)
        || agent.is_compacting(now);
    (now >= raised_at && !progressed).then_some(raised_at)
}

fn no_request_label(after_secs: u32) -> String {
    let after = crate::utils::time::format_duration_compact(std::time::Duration::from_secs(
        u64::from(after_secs),
    ));
    format!("sent no request to the model {after} after the prompt; look at its pane")
}

fn records_request_starts(agent: &AgentState) -> bool {
    let version = agent
        .context
        .as_ref()
        .and_then(|context| context.agent_version.as_deref());
    crate::agents::spec_by_kind(agent.kind.as_str())
        .is_some_and(|spec| spec.capabilities.request_start_record.covers(version))
}

fn open_turn_request(agent: &AgentState) -> Option<Timestamp> {
    if let Some(request_at) = agent.unrecorded_turn_request() {
        return Some(request_at);
    }
    let context = agent.context.as_ref()?;
    let opened = agent
        .turn_started_at
        .filter(|_| records_request_starts(agent))?;
    let before_open = |at: Option<Timestamp>| at.filter(|at| *at < opened);
    let open_since = before_open(agent.turn_ended_at)
        .max(before_open(agent.pinged_at))
        .max(before_open(context.latest_unstopped_rest()))
        .or_else(|| before_open(agent.registered_at));
    context
        .recorded_request_at
        .filter(|at| *at >= opened || open_since.is_some_and(|closed| *at > closed))
}

fn wait_released_at(agent: &AgentState) -> Option<Timestamp> {
    let context = agent.context.as_ref()?;
    waiting_permission_settled_at(agent, Some(context)).max(context.wait_released_at)
}

fn quiet_since(agent: &AgentState, last_activity: Timestamp) -> Timestamp {
    [open_turn_request(agent), wait_released_at(agent)]
        .into_iter()
        .flatten()
        .fold(last_activity, Timestamp::max)
}

fn is_tool_looping(status: AgentStatus, repeat: Option<&ToolRepeat>, attention_after: u32) -> bool {
    status == AgentStatus::Running && repeat.is_some_and(|repeat| repeat.count >= attention_after)
}

pub fn is_turn_dead(
    status: AgentStatus,
    context: Option<&AgentContext>,
    last_activity: Timestamp,
) -> bool {
    active_turn_error(status, context, last_activity).is_some()
}

fn display_turn_error(
    status: AgentStatus,
    context: Option<&AgentContext>,
    last_activity: Timestamp,
    turn_started_at: Option<Timestamp>,
) -> Option<&AgentTurnError> {
    active_turn_error(status, context, last_activity)
        .or_else(|| terminal_turn_error(status, context, turn_started_at))
}

fn active_turn_error(
    status: AgentStatus,
    context: Option<&AgentContext>,
    last_activity: Timestamp,
) -> Option<&AgentTurnError> {
    if status != AgentStatus::Running {
        return None;
    }
    context
        .and_then(|context| context.turn_error.as_ref())
        .filter(|error| error.at > last_activity)
}

fn waiting_turn_ended(context: Option<&AgentContext>, last_activity: Timestamp) -> bool {
    active_turn_error(AgentStatus::Running, context, last_activity)
        .is_some_and(|error| error.ended_turn)
}

fn waiting_permission_settled_at(
    agent: &AgentState,
    context: Option<&AgentContext>,
) -> Option<Timestamp> {
    let since = agent.settleable_permission_since()?;
    context
        .and_then(|context| context.permission_settle)
        .filter(|proof| proof.answers(since))
        .map(|proof| proof.at)
}

fn waiting_permission_settled(agent: &AgentState, context: Option<&AgentContext>) -> bool {
    waiting_permission_settled_at(agent, context).is_some()
}

fn terminal_turn_error(
    status: AgentStatus,
    context: Option<&AgentContext>,
    turn_started_at: Option<Timestamp>,
) -> Option<&AgentTurnError> {
    if status != AgentStatus::Failed {
        return None;
    }
    let started = turn_started_at?;
    context
        .and_then(|context| context.turn_error.as_ref())
        .filter(|error| error.at >= started)
}

pub fn settled_outcome(
    status: AgentStatus,
    context: Option<&AgentContext>,
    last_activity: Timestamp,
) -> Option<TurnSettleOutcome> {
    settled_marker(status, context, last_activity).map(|settle| settle.outcome)
}

pub(crate) fn raised_ask_lifts(
    status: AgentStatus,
    phase: TurnPhase,
    raised_ask: Option<&RaisedAsk>,
) -> Option<&RaisedAsk> {
    raised_ask.filter(|_| {
        matches!(status, AgentStatus::Idle | AgentStatus::Success) && phase != TurnPhase::Parked
    })
}

fn settled_marker(
    status: AgentStatus,
    context: Option<&AgentContext>,
    last_activity: Timestamp,
) -> Option<TurnSettle> {
    let settle = context.and_then(AgentContext::resting_marker)?;
    if settle.at <= last_activity {
        return None;
    }
    let admitted = match settle.outcome {
        TurnSettleOutcome::Interrupted => {
            matches!(status, AgentStatus::Running | AgentStatus::Waiting)
        }
        TurnSettleOutcome::Complete
        | TurnSettleOutcome::PlanProposed
        | TurnSettleOutcome::NativeWait => status == AgentStatus::Running,
    };
    admitted.then_some(settle)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitingResolution {
    NotWaiting,
    Interrupted,
    TurnEnded,
    Held,
    Answered,
    InReview,
}

impl WaitingResolution {
    fn resolve(
        status: AgentStatus,
        context: Option<&AgentContext>,
        last_activity: Timestamp,
        agent: Option<&AgentState>,
        now: Timestamp,
    ) -> Self {
        if status != AgentStatus::Waiting {
            return Self::NotWaiting;
        }
        if settled_outcome(status, context, last_activity) == Some(TurnSettleOutcome::Interrupted) {
            return Self::Interrupted;
        }
        if waiting_turn_ended(context, last_activity) {
            return Self::TurnEnded;
        }
        let Some(agent) = agent else {
            return Self::Held;
        };
        if waiting_permission_settled(agent, context) {
            return Self::Answered;
        }
        if agent
            .open_ask
            .as_ref()
            .is_none_or(|ask| ask.native_key.is_none())
            && agent
                .waiting_since
                .is_some_and(|since| agent.last_activity > since)
        {
            return Self::Answered;
        }
        if agent.is_reviewing_permission(now) {
            return Self::InReview;
        }
        Self::Held
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "at", rename_all = "snake_case")]
pub enum DelegatedWaitStart {
    Fixed(Timestamp),
    Refreshed(Timestamp),
    #[default]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegatedWait {
    pub child_id: String,
    pub kind: AgentKind,
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<crate::ids::PaneId>,
    #[serde(default)]
    pub start: DelegatedWaitStart,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_turn_running: bool,
}

impl DelegatedWait {
    pub fn label(&self) -> String {
        match self.detail.as_deref() {
            Some(detail) => format!("@{}: {detail}", self.handle),
            None => format!("@{}: waiting for input", self.handle),
        }
    }

    pub fn notification_body(&self) -> String {
        match self.detail.as_deref() {
            Some(detail) => format!("@{}: {detail}", self.handle),
            None => format!("@{} is waiting for input.", self.handle),
        }
    }

    pub const fn start_at(&self) -> Option<Timestamp> {
        match self.start {
            DelegatedWaitStart::Fixed(at) | DelegatedWaitStart::Refreshed(at) => Some(at),
            DelegatedWaitStart::Unknown => None,
        }
    }

    pub const fn stable_since(&self) -> Option<Timestamp> {
        match self.start {
            DelegatedWaitStart::Fixed(at) => Some(at),
            DelegatedWaitStart::Refreshed(_) | DelegatedWaitStart::Unknown => None,
        }
    }
}

struct RowEvidence<'a> {
    tool_repeat: Option<&'a ToolRepeat>,
    has_live_child: bool,
    delegated_park: Option<(AgentStatus, &'a str)>,
    has_delegated_wait: bool,
    demotion: &'a super::ParkDemotion,
    stalled_after_secs: u32,
    no_request_after_secs: u32,
    tool_repeat_attention_after: u32,
    card_agent: Option<&'a AgentState>,
}

enum Rung<'a> {
    Held,
    NativeWait,
    Decided(AgentStatus, RungLabel<'a>),
    Open,
}

enum RungLabel<'a> {
    Keep,
    Stalled,
    Budget(&'a BudgetPark),
    TurnError(&'a AgentTurnError),
    Delegated(&'a str),
    Loop(&'a ToolRepeat),
    NoRequest {
        raised_at: Timestamp,
        after_secs: u32,
    },
}

fn walk_rungs<'a>(
    source: Option<&'a AgentState>,
    status: &mut AgentStatus,
    phase: &mut TurnPhase,
    context: Option<&'a AgentContext>,
    last_activity: Timestamp,
    row: Option<&RowEvidence<'a>>,
    now: Timestamp,
) -> Rung<'a> {
    use AgentStatus::{Failed, Idle, Paused, Running, Success, Waiting};
    let keep = |status| Rung::Decided(status, RungLabel::Keep);
    let waiting_agent = source.or_else(|| row.and_then(|row| row.card_agent));
    let last_activity = match waiting_agent.and_then(AgentState::unrecorded_turn_request) {
        Some(request_at) => {
            (*status, *phase) = (Running, TurnPhase::Reasoning);
            last_activity.max(request_at)
        }
        None => last_activity,
    };
    let interrupted =
        match WaitingResolution::resolve(*status, context, last_activity, waiting_agent, now) {
            WaitingResolution::NotWaiting => false,
            WaitingResolution::Held => return Rung::Held,
            WaitingResolution::Interrupted => {
                *status = Idle;
                true
            }
            WaitingResolution::TurnEnded
            | WaitingResolution::Answered
            | WaitingResolution::InReview => {
                (*status, *phase) = (Running, TurnPhase::Reasoning);
                false
            }
        };
    let status = *status;
    let settled = settled_outcome(status, context, last_activity);
    if matches!(
        settled,
        Some(TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed)
    ) {
        return Rung::NativeWait;
    }
    if !interrupted && let Some(park) = source.and_then(|agent| agent.budget_park.as_ref()) {
        return Rung::Decided(Paused, RungLabel::Budget(park));
    }
    let turn_started_at = source
        .and_then(|agent| agent.turn_started_at)
        .or_else(|| row.and_then(|row| row.card_agent?.turn_started_at));
    if let Some(error) = display_turn_error(status, context, last_activity, turn_started_at) {
        if let Some((row, agent)) = row.zip(source)
            && row.demotion.left_model(agent, now)
        {
            return keep(if matches!(status, Running | Failed) {
                Idle
            } else {
                status
            });
        }
        let status = match error.class {
            TurnErrorClass::PausedRateLimit
            | TurnErrorClass::PausedSpendLimit
            | TurnErrorClass::PausedOverloaded => Paused,
            TurnErrorClass::Unknown | TurnErrorClass::Failed | TurnErrorClass::NotEntitled => {
                Failed
            }
        };
        let demoted = status == Paused
            && row
                .zip(source)
                .is_some_and(|(row, agent)| row.demotion.is_spent(agent, error.class));
        let status = if demoted { Failed } else { status };
        return Rung::Decided(status, RungLabel::TurnError(error));
    }
    if let Some(row) = row
        && matches!(status, Idle | Success | Running)
    {
        if !row.has_delegated_wait
            && let Some((status, label)) = row.delegated_park
        {
            return Rung::Decided(status, RungLabel::Delegated(label));
        }
        if row.has_live_child {
            return keep(Running);
        }
    }
    match settled {
        Some(TurnSettleOutcome::Complete) => return keep(Success),
        Some(TurnSettleOutcome::Interrupted) => return keep(Idle),
        Some(TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed) | None => {}
    }
    if status == Running && *phase == TurnPhase::Parked {
        return keep(Success);
    }
    let Some(row) = row else {
        return Rung::Open;
    };
    let looping = |repeat: &&ToolRepeat| {
        is_tool_looping(status, Some(repeat), row.tool_repeat_attention_after)
    };
    if let Some(repeat) = row.tool_repeat.filter(looping) {
        return Rung::Decided(Failed, RungLabel::Loop(repeat));
    }
    if !row.has_delegated_wait
        && let Some(raised_at) = row
            .card_agent
            .and_then(|agent| unrequested_turn_alert(agent, status, now, row.no_request_after_secs))
    {
        let after_secs = row.no_request_after_secs;
        return Rung::Decided(
            Waiting,
            RungLabel::NoRequest {
                raised_at,
                after_secs,
            },
        );
    }
    let quiet_since = row
        .card_agent
        .map_or(last_activity, |agent| quiet_since(agent, last_activity));
    if !row.has_delegated_wait && is_stalled(status, quiet_since, now, row.stalled_after_secs) {
        let spent = row
            .card_agent
            .is_some_and(|agent| row.demotion.window_spent(&agent.login_key()));
        return if spent {
            keep(Paused)
        } else {
            Rung::Decided(Failed, RungLabel::Stalled)
        };
    }
    Rung::Open
}

fn turn_error_words(error: &AgentTurnError) -> String {
    let words = || error.class.words().to_owned();
    error.label.clone().unwrap_or_else(words)
}

fn project_refusal(
    agent: &AgentState,
    status: &mut AgentStatus,
    phase: &mut TurnPhase,
    turn_error_label: &mut Option<String>,
    demotion: &super::ParkDemotion,
    now: Timestamp,
) {
    let Some(label) = demotion.refused(agent, *status, now) else {
        return;
    };
    *status = AgentStatus::Failed;
    *phase = TurnPhase::Idle;
    if let Some(label) = label {
        *turn_error_label = Some(label.to_owned());
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "each slot is a card field the projection writes in place, and the row facts \
              are positional so no field of a request struct widens the surface"
)]
pub(crate) fn project_display(
    source: Option<&AgentState>,
    card_agent: Option<&AgentState>,
    status: &mut AgentStatus,
    stalled: &mut bool,
    phase: &mut TurnPhase,
    turn_error_label: &mut Option<String>,
    overlay_raised_at: &mut Option<Timestamp>,
    ask_detail: &mut Option<String>,
    extra_questions: &mut usize,
    permission_tool: &mut Option<ToolUse>,
    plan_excerpt: &mut Option<String>,
    delegated_wait_slot: &mut Option<DelegatedWait>,
    context: Option<&AgentContext>,
    last_activity: Timestamp,
    tool_repeat: Option<&ToolRepeat>,
    has_live_child: bool,
    delegated_park: Option<(AgentStatus, &str)>,
    delegated_wait: Option<&DelegatedWait>,
    demotion: &super::ParkDemotion,
    now: Timestamp,
    stalled_after_secs: u32,
    no_request_after_secs: u32,
    tool_repeat_attention_after: u32,
) {
    use AgentStatus::{Failed, Idle, Running, Sleeping, Success, Waiting};
    *stalled = false;
    let row = Some(&RowEvidence {
        tool_repeat,
        has_live_child,
        delegated_park,
        has_delegated_wait: delegated_wait.is_some(),
        demotion,
        stalled_after_secs,
        no_request_after_secs,
        tool_repeat_attention_after,
        card_agent,
    });
    let mut open = *status;
    let decided = match walk_rungs(source, &mut open, phase, context, last_activity, row, now) {
        Rung::Held => {
            *delegated_wait_slot = None;
            return;
        }
        Rung::NativeWait => {
            *status = Waiting;
            *phase = TurnPhase::Idle;
            *delegated_wait_slot = None;
            return;
        }
        Rung::Decided(status, label) => Some((status, label)),
        Rung::Open => None,
    };
    let rested = source.map_or(open, |agent| agent.rested_status(now));
    let (projected, label) = decided.unwrap_or((rested, RungLabel::Keep));
    let mut projected = source.map_or(projected, |agent| agent.display_rest_status(projected));
    if matches!(rested, Idle | Success) && *phase != TurnPhase::Parked {
        *phase = TurnPhase::Idle;
    }
    match label {
        RungLabel::Keep => {}
        RungLabel::Stalled => *stalled = true,
        RungLabel::Budget(park) => *turn_error_label = Some(park.label()),
        RungLabel::TurnError(error) => turn_error_label.clone_from(&error.label),
        RungLabel::Delegated(label) => *turn_error_label = Some(label.to_owned()),
        RungLabel::Loop(repeat) => {
            *turn_error_label = Some(format!("loop: {} ×{}", repeat.tool, repeat.count));
        }
        RungLabel::NoRequest {
            raised_at,
            after_secs,
        } => {
            *turn_error_label = Some(no_request_label(after_secs));
            *overlay_raised_at = Some(raised_at);
        }
    }
    if let Some(agent) = card_agent {
        project_refusal(
            agent,
            &mut projected,
            phase,
            turn_error_label,
            demotion,
            now,
        );
    }
    if let Some(alert) = source.and_then(|agent| agent.alert.as_ref()) {
        projected = Failed;
        *turn_error_label = Some(alert.text.clone());
        *overlay_raised_at = Some(alert.raised_at);
    } else if let Some(agent) = source.or(card_agent)
        && let Some(ask) = raised_ask_lifts(projected, *phase, agent.raised_ask.as_ref())
    {
        projected = Waiting;
        *ask_detail = ask.detail();
        *extra_questions = 0;
        *permission_tool = None;
        *plan_excerpt = None;
        *overlay_raised_at = Some(agent.raised_ask_overlay_at(ask));
    }
    if let Some(wait) = delegated_wait
        && !projected.is_actionable()
    {
        let own_turn_running = projected == Running;
        projected = Waiting;
        *turn_error_label = None;
        *ask_detail = None;
        *extra_questions = 0;
        *permission_tool = None;
        *plan_excerpt = None;
        *overlay_raised_at = None;
        *delegated_wait_slot = Some(DelegatedWait {
            own_turn_running,
            ..wait.clone()
        });
    } else {
        *delegated_wait_slot = None;
    }
    *status = projected;
    if projected != Running
        && !(matches!(projected, Success | Sleeping) && *phase == TurnPhase::Parked)
    {
        *phase = TurnPhase::Idle;
    }
}

pub const COMPACTING_WINDOW_SECS: i64 = 90;

const PERMISSION_REVIEW_WINDOW_SECS: u64 = 60;

const PROMPT_LABEL_MAX_CHARS: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentCardRef<'a> {
    pub kind: &'a AgentKind,
    pub agent_id: &'a AgentSessionId,
    pub name: Option<&'a str>,
    pub launch: Option<&'a AgentSessionId>,
}

impl<'a> AgentCardRef<'a> {
    pub const fn new(
        kind: &'a AgentKind,
        agent_id: &'a AgentSessionId,
        name: Option<&'a str>,
    ) -> Self {
        Self {
            kind,
            agent_id,
            name,
            launch: None,
        }
    }

    #[must_use]
    pub const fn with_launch(mut self, launch: Option<&'a AgentSessionId>) -> Self {
        self.launch = launch;
        self
    }

    pub fn matches(self, other: Self) -> bool {
        let same_session = self.kind == other.kind && self.agent_id == other.agent_id;
        if let (Some(launch), Some(other_launch)) = (self.launch, other.launch) {
            return launch == other_launch || same_session;
        }
        same_session || (self.kind == other.kind && self.name.is_some() && self.name == other.name)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftCompactMark {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compactions: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rung: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_water_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_water_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_owed: Option<OwedContinue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedContinue {
    pub message_id: MessageId,
    pub queued_at: Timestamp,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub past_stop: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StallInterruptMark {
    pub message_id: MessageId,
    pub queued_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TuneSetting {
    KeepWarm,
    IdleCompact,
    SmartCompact,
    Budget,
}

impl std::fmt::Display for TuneSetting {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::KeepWarm => "keep-warm",
            Self::IdleCompact => "idle-compact",
            Self::SmartCompact => "smart-compact",
            Self::Budget => "budget",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuneOverride<T> {
    pub value: T,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTune {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<TuneOverride<crate::config::KeepWarm>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_compact: Option<TuneOverride<crate::config::IdleCompact>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart_compact: Option<TuneOverride<crate::config::FlipCompact>>,
}

impl AgentTune {
    pub(crate) fn keep_warm(&self) -> Option<Option<std::time::Duration>> {
        self.keep_warm.as_ref().map(|setting| match &setting.value {
            crate::config::KeepWarm::Off => None,
            crate::config::KeepWarm::For(horizon) => Some(*horizon),
        })
    }

    pub(crate) fn idle_compact(&self) -> Option<Option<u64>> {
        self.idle_compact
            .as_ref()
            .map(|setting| match &setting.value {
                crate::config::IdleCompact::Off => None,
                crate::config::IdleCompact::Tokens(floor) => Some(*floor),
            })
    }

    pub(crate) fn smart_compact(&self) -> Option<Option<crate::config::AutoCompact>> {
        self.smart_compact
            .as_ref()
            .map(|setting| match &setting.value {
                crate::config::FlipCompact::Off => None,
                crate::config::FlipCompact::Threshold(line) => Some(*line),
            })
    }

    pub(crate) fn apply(
        &mut self,
        setting: TuneSetting,
        value: Option<&str>,
        at: Timestamp,
        by: Option<&str>,
    ) -> serde_json::Result<bool> {
        match setting {
            TuneSetting::KeepWarm => TuneOverride::apply(&mut self.keep_warm, value, at, by),
            TuneSetting::IdleCompact => TuneOverride::apply(&mut self.idle_compact, value, at, by),
            TuneSetting::SmartCompact => {
                TuneOverride::apply(&mut self.smart_compact, value, at, by)
            }
            TuneSetting::Budget => Ok(false),
        }
    }

    fn is_empty(&self) -> bool {
        self.keep_warm.is_none() && self.idle_compact.is_none() && self.smart_compact.is_none()
    }
}

impl<T: serde::de::DeserializeOwned + PartialEq> TuneOverride<T> {
    fn apply(
        setting: &mut Option<Self>,
        raw: Option<&str>,
        at: Timestamp,
        by: Option<&str>,
    ) -> serde_json::Result<bool> {
        let next = raw
            .map(|raw| {
                serde_json::from_value(serde_json::json!(raw)).map(|value| Self {
                    value,
                    at,
                    by: by.map(str::to_owned),
                })
            })
            .transpose()?;
        if *setting == next {
            return Ok(false);
        }
        *setting = next;
        Ok(true)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptVerdict {
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub molted_from: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaced: bool,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior_launch_ids: Vec<AgentSessionId>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub epoch: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub launch_bound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launch_warnings: Vec<String>,
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub name_explicit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_scope: Option<crate::config::effective::ProfileScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<LoginName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<Box<super::TierStamp>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub middleware: Option<Box<super::MiddlewareStamp>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub labels: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Box<super::LaunchRecord>>,
    #[serde(flatten, with = "crate::agents::definition::durable_opt_mode")]
    pub mode: Option<crate::agents::PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::config::Isolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_isolation: Option<crate::config::Isolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_task: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loop_booked_by: Vec<crate::agents::LaunchedBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_on: Option<crate::config::CheckOn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_fire: Option<crate::ids::FireId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<super::observation::Automation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_lane: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<crate::ids::Lane>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_at: Option<Timestamp>,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_verdict: Option<KeptVerdict>,
    #[serde(default)]
    pub phase: TurnPhase,
    pub pane: Option<PaneRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_owner: Option<RuntimeOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_depth: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_by: Option<crate::agents::LaunchedBy>,
    #[serde(default, skip_serializing_if = "crate::agents::ReportTo::is_launcher")]
    pub report_to: crate::agents::ReportTo,
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untrusted_checkout: bool,
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub worktree_branches: BTreeSet<String>,
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_wake_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::agents::SessionOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_from: Option<AgentSessionId>,
    pub model: Option<String>,
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<String>,
    #[serde(default, skip_serializing_if = "AgentTune::is_empty")]
    pub tune: AgentTune,
    #[serde(default, flatten)]
    pub usage: AgentUsageSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<AgentContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<SignIn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_park: Option<BudgetPark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_waits: Vec<PendingWait>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub due_messages: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_stop: Option<PendingIdleStop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_ask: Option<RaisedAsk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<CardAlert>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hibernation: Option<Hibernation>,
    #[serde(skip)]
    pub hibernation_transition: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_shells: Vec<BackgroundShell>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_scripts: Vec<BackgroundScript>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_outcome: Option<super::SubagentOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<super::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_end_reason: Option<super::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_ended_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_turn_started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keepalive_since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ping_turn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinged_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping_opened_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_turn: Option<PriorTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_ask: Option<OpenAsk>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_asks: Vec<QueuedAsk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_turn_id: Option<String>,
    #[serde(
        default,
        alias = "interrupted_turn_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub closed_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacting_since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub compaction_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_at: Option<Timestamp>,
    #[serde(
        default,
        rename = "soft_compact_mark",
        skip_serializing_if = "Option::is_none"
    )]
    pub soft_compact: Option<SoftCompactMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_interrupt: Option<StallInterruptMark>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_calls: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_repeat: Option<ToolRepeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<ToolUse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compact_command_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_reading_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_compaction_evidence: Option<RetiredReading>,
    #[serde(default, skip_serializing_if = "RetiredReadings::is_empty")]
    pub retired_reading: RetiredReadings,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compaction_retired: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacted_unmeasured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_awaiting_prompt: Option<Timestamp>,
    pub last_seen: Timestamp,
    pub last_activity: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_screen_at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorTurn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_at: Option<Timestamp>,
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransitionMode {
    Edge,
    KeepaliveEdge,
    Snapshot,
}

pub fn launch_members<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    kind: &AgentKind,
    id: &AgentSessionId,
) -> Vec<&'a AgentState> {
    let alias = agents
        .clone()
        .into_iter()
        .find(|agent| &agent.kind == kind && &agent.agent_id == id && !agent.is_provider_subagent())
        .and_then(|agent| agent.launch_id.as_ref());
    agents
        .into_iter()
        .filter(|agent| {
            !agent.is_provider_subagent()
                && ((&agent.kind == kind
                    && (agent.answers_to(id)
                        || alias.is_some_and(|alias| agent.launch_key() == alias)))
                    || agent
                        .launch_id
                        .as_ref()
                        .is_some_and(|launch| launch == id || alias == Some(launch)))
        })
        .collect()
}

pub fn launch_holder<'a>(members: &[&'a AgentState]) -> Vec<&'a AgentState> {
    let holders = LaunchHolders::new(members.iter().copied());
    members
        .iter()
        .copied()
        .filter(|agent| !holders.replaced(agent))
        .collect()
}

pub fn session_row<'a>(agents: &'a [AgentState], session: &AgentState) -> Option<&'a AgentState> {
    let named =
        |agent: &&AgentState| agent.kind == session.kind && agent.agent_id == session.agent_id;
    if let Some(row) = agents.iter().find(named) {
        return Some(row);
    }
    if !session.agent_id.is_provisional() {
        return None;
    }
    let mut adopters = agents.iter().filter(|agent| {
        agent.kind == session.kind
            && agent.ended_at.is_none()
            && agent.launch_id.as_ref() == Some(session.launch_key())
            && agent.epoch == session.epoch
    });
    let adopter = adopters.next()?;
    adopters.next().is_none().then_some(adopter)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentEnd {
    Unknown,
    Live,
    Ended,
}

pub fn agent_end<'a>(
    agents: impl IntoIterator<Item = &'a AgentState> + Clone,
    kind: &AgentKind,
    id: &AgentSessionId,
) -> AgentEnd {
    let members = launch_members(agents, kind, id);
    if members.is_empty() {
        return AgentEnd::Unknown;
    }
    if launch_holder(&members)
        .iter()
        .all(|agent| agent.session_over())
    {
        AgentEnd::Ended
    } else {
        AgentEnd::Live
    }
}

pub fn epoch_stood<'a>(
    agents: impl IntoIterator<Item = &'a AgentState>,
    launch: &AgentSessionId,
    epoch: u32,
) -> bool {
    agents.into_iter().any(|agent| {
        agent.launch_id.as_ref() == Some(launch) && agent.epoch == epoch && agent.stands()
    })
}

pub struct LaunchHolders<'a> {
    standing: std::collections::HashMap<&'a AgentSessionId, u32>,
}

impl<'a> LaunchHolders<'a> {
    pub fn new(agents: impl IntoIterator<Item = &'a AgentState>) -> Self {
        let mut standing = std::collections::HashMap::new();
        for agent in agents.into_iter().filter(|agent| agent.stands()) {
            standing
                .entry(agent.launch_key())
                .and_modify(|epoch: &mut u32| *epoch = (*epoch).max(agent.epoch))
                .or_insert(agent.epoch);
        }
        Self { standing }
    }

    pub fn replaced(&self, agent: &AgentState) -> bool {
        self.standing
            .get(agent.launch_key())
            .is_some_and(|&epoch| !(agent.stands() && agent.epoch == epoch))
    }
}

impl AgentState {
    pub fn fast_mode(&self) -> bool {
        self.context
            .as_ref()
            .and_then(|context| context.fast)
            .unwrap_or_else(|| self.record.as_ref().and_then(|record| record.fast) == Some(true))
    }

    pub fn observe_prompt(&mut self, prompt: &str, prompt_wake_only: bool) {
        let label = single_line_prefix(prompt, PROMPT_LABEL_MAX_CHARS);
        if self.first_prompt.is_none() && usable_description(prompt) {
            self.first_prompt = label.clone();
        }
        self.prompt = label;
        self.prompt_wake_only = prompt_wake_only;
    }

    pub(crate) fn normalize_prompt_labels(&mut self) {
        for prompt in [&mut self.first_prompt, &mut self.prompt] {
            *prompt = prompt
                .as_deref()
                .and_then(|text| single_line_prefix(text, PROMPT_LABEL_MAX_CHARS));
        }
    }

    pub(crate) fn trim_ended_text(&mut self) {
        if self.ended_at.is_none() {
            return;
        }
        if let Some(pane) = &mut self.pane {
            pane.spawn_command = None;
            pane.foreground_cmdline = None;
        }
    }

    pub(crate) fn apply_activity(&mut self, touch: &crate::agent_activity::AgentActivity) {
        self.last_tool_at = touch.tool_at;
        self.current_tool = touch.current_tool().filter(|_| {
            touch
                .running_tool_at
                .is_none_or(|at| self.turn_started_at.is_none_or(|started| at >= started))
        });
        if touch.at >= self.last_activity {
            if self.unrecorded_turn_request().is_none() {
                self.last_activity = touch.at;
            }
            self.tool_repeat = touch.repeat.clone();
        }
    }

    pub fn last_request_at(&self) -> Option<Timestamp> {
        self.recorded_request_at().or_else(|| {
            let closed_ping = match (self.ping_opened_at, self.pinged_at) {
                (Some(open), Some(close)) if open <= close => Some(open),
                (_, close) => close,
            };
            self.real_request().max(closed_ping)
        })
    }

    pub fn last_request_recorded(&self) -> bool {
        self.recorded_request_at().is_some()
    }

    fn recorded_request_at(&self) -> Option<Timestamp> {
        let recorded = self.context.as_ref()?.recorded_request_at?;
        let mut inputs = [
            self.prior_turn.and_then(|prior| prior.started_at),
            self.turn_started_at,
            self.last_tool_at,
            self.ping_opened_at,
        ];
        inputs.sort_unstable();
        let [.., before_newest, newest] = inputs;
        let latest_input = if self.limit_refusal() {
            before_newest
        } else {
            newest
        };
        (latest_input <= Some(recorded)).then_some(recorded)
    }

    pub fn request_key(&self) -> Option<Timestamp> {
        self.real_request().max(self.pinged_at)
    }

    fn real_request(&self) -> Option<Timestamp> {
        let (started, ended) = self.request_turn();
        ended.and_then(|end| {
            started
                .max(self.last_tool_at)
                .map(|request| request.min(end))
        })
    }

    fn request_turn(&self) -> (Option<Timestamp>, Option<Timestamp>) {
        let (Some(prior), Some(started), Some(ended)) =
            (self.prior_turn, self.turn_started_at, self.turn_ended_at)
        else {
            return (self.turn_started_at, self.turn_ended_at);
        };
        let refused = ended >= started
            && self.last_tool_at.is_none_or(|tool| tool < started)
            && self.last_tool_at <= prior.ended_at
            && self.limit_refusal();
        if refused {
            (prior.started_at, prior.ended_at)
        } else {
            (self.turn_started_at, self.turn_ended_at)
        }
    }

    fn limit_refusal(&self) -> bool {
        let latest_input = self
            .turn_started_at
            .max(self.last_tool_at)
            .max(self.ping_opened_at);
        display_turn_error(
            self.status,
            self.context.as_ref(),
            self.last_activity,
            self.turn_started_at,
        )
        .is_some_and(|error| error.class.is_limit() && Some(error.at) >= latest_input)
    }

    pub(crate) fn prior_turn_for_next(&self) -> Option<PriorTurn> {
        let refusable = self.turn_started_at.is_some()
            && (self.turn_ended_at < self.turn_started_at || self.status == AgentStatus::Failed);
        if refusable && self.prior_turn.is_some() {
            return self.prior_turn;
        }
        Some(PriorTurn {
            started_at: self.turn_started_at,
            ended_at: self.turn_ended_at,
        })
    }

    pub fn runs_in(&self, machine: crate::config::Isolation) -> crate::config::Isolation {
        self.effective_isolation
            .unwrap_or_else(|| crate::config::Isolation::resolve(self.isolation, None, machine))
    }

    pub(super) fn compact_seat(&self) -> crate::config::CompactSeat {
        match self.team {
            Some(_) => crate::config::CompactSeat::Team,
            None => crate::config::CompactSeat::Solo,
        }
    }

    pub fn lane_path(&self) -> Option<&str> {
        self.lane_checkout().or(self.worktree_path.as_deref())
    }

    pub fn working_path(&self) -> Option<&str> {
        self.checkout.as_deref().or(self.worktree_path.as_deref())
    }

    pub fn lane_checkout(&self) -> Option<&str> {
        self.lane
            .as_ref()
            .map(crate::ids::Lane::path)
            .or(self.checkout.as_deref())
    }

    pub fn lane_name(&self) -> Option<crate::ids::LaneName> {
        self.lane.as_ref().map(crate::ids::Lane::routing_name)
    }

    pub fn team_instance(&self) -> Option<crate::ids::TeamInstanceId> {
        let team = self.team.as_deref().filter(|team| !team.is_empty())?;
        crate::ids::TeamInstanceId::new(team, self.lane_name()).ok()
    }

    pub fn in_trunk(&self) -> bool {
        self.lane.as_ref().is_some_and(crate::ids::Lane::is_trunk)
    }

    pub(crate) fn project_lane(&mut self) {
        let Some(lane) = &self.lane else {
            return;
        };
        self.channel = lane.pin_name().map(Into::into);
        self.root_lane = lane.is_trunk();
    }

    pub(crate) fn seed(
        kind: AgentKind,
        agent_id: AgentSessionId,
        status: AgentStatus,
        at: Timestamp,
    ) -> Self {
        Self {
            agent_id,
            molted_from: None,
            replaced: false,
            launch_id: None,
            prior_launch_ids: Vec::new(),
            epoch: 0,
            launch_bound: false,
            system_prompt_digest: None,
            launch_warnings: Vec::new(),
            kind,
            name: None,
            name_explicit: false,
            kind_ordinal: None,
            profile: None,
            login: None,
            tier: None,
            middleware: None,
            labels: BTreeSet::new(),
            record: None,
            mode: None,
            isolation: None,
            effective_isolation: None,
            role: None,
            team: None,
            loop_task: None,
            loop_booked_by: Vec::new(),
            loop_on: None,
            loop_fire: None,
            automation: None,
            launch_group: None,
            launch_ordinal: None,
            channel: None,
            root_lane: false,
            lane: None,
            ended_at: None,
            resumed_at: None,
            status,
            finished_at: None,
            kept_verdict: None,
            phase: match status {
                AgentStatus::Running => TurnPhase::Reasoning,
                _ => TurnPhase::Idle,
            },
            pane: None,
            runtime_owner: None,
            parent_agent_id: None,
            parent_agent_kind: None,
            launch_depth: None,
            launched_by: None,
            report_to: crate::agents::ReportTo::Launcher,
            profile_scope: None,
            worktree_path: None,
            checkout: None,
            add_dirs: Vec::new(),
            untrusted_checkout: false,
            worktree_branch: None,
            worktree_branches: BTreeSet::new(),
            task: None,
            first_prompt: None,
            prompt: None,
            prompt_wake_only: false,
            description: None,
            transcript_path: None,
            origin: None,
            account_key: None,
            compacted_from: None,
            model: None,
            effort: None,
            budget: None,
            tune: AgentTune::default(),
            usage: AgentUsageSummary::default(),
            context: None,
            sign_in: None,
            budget_park: None,
            pending_waits: Vec::new(),
            due_messages: 0,
            hibernation: None,
            hibernation_transition: false,
            idle_stop: None,
            raised_ask: None,
            alert: None,
            background_shells: Vec::new(),
            background_scripts: Vec::new(),
            subagent_description: None,
            subagent_cost_usd: None,
            subagent_started_at: None,
            subagent_outcome: None,
            end_reason: None,
            predecessor_end_reason: None,
            turn_started_at: None,
            turn_ended_at: None,
            last_tool_at: None,
            user_turn_started_at: None,
            last_prompt_at: None,
            keepalive_since: None,
            ping_turn: false,
            pinged_at: None,
            ping_opened_at: None,
            prior_turn: None,
            waiting_since: None,
            open_ask: None,
            queued_asks: Vec::new(),
            started_turn_id: None,
            superseded_turn_id: None,
            closed_turn_id: None,
            compacting_since: None,
            compaction_count: 0,
            compacted_at: None,
            soft_compact: None,
            stall_interrupt: None,
            tool_calls: BTreeMap::new(),
            tool_repeat: None,
            current_tool: None,
            last_compact_command_tokens: None,
            retired_context_tokens: None,
            usage_reading_at: None,
            pending_compaction_evidence: None,
            retired_reading: RetiredReadings::default(),
            compaction_retired: false,
            compacted_unmeasured: false,
            compacted_awaiting_prompt: None,
            last_seen: at,
            last_activity: at,
            registered_at: Some(at),
            on_screen_at: None,
        }
    }

    pub fn card_ref(&self) -> AgentCardRef<'_> {
        AgentCardRef::new(&self.kind, &self.agent_id, self.name.as_deref())
            .with_launch(self.launch_id.as_ref())
    }

    pub fn is_launched_child(&self) -> bool {
        self.parent_agent_id.is_some() && self.launch_depth.is_some()
    }

    pub fn resumable(&self) -> bool {
        super::registry::session_resumable(self.kind.as_str(), &self.agent_id)
            && self
                .worktree_path
                .as_deref()
                .is_some_and(|path| !path.is_empty())
    }

    pub(crate) fn rest_instant(&self) -> Option<Timestamp> {
        if let Some(finished) = self.finished_at {
            return Some(finished);
        }
        let ended_mid_prompted_turn = self.last_prompt_at.is_some_and(|prompted| {
            self.turn_ended_at.is_none_or(|ended| ended < prompted)
                && self
                    .turn_started_at
                    .is_none_or(|started| started <= prompted)
        });
        if ended_mid_prompted_turn && let Some(ended) = self.ended_at {
            return Some(ended);
        }
        match (self.turn_ended_at, self.last_prompt_at) {
            (Some(ended), Some(prompted)) => Some(ended.max(prompted)),
            (Some(ended), None) => Some(ended),
            (None, Some(prompted)) => Some(prompted),
            (None, None) => self.registered_at,
        }
    }

    pub(crate) fn is_at_rest(
        &self,
        status: AgentStatus,
        phase: TurnPhase,
        compacting: bool,
        stalled: bool,
        finished_at: Option<Timestamp>,
    ) -> bool {
        let live_never_started = self.ended_at.is_none()
            && self.last_prompt_at.is_none()
            && self.turn_ended_at.is_none()
            && finished_at.is_none();
        !matches!(
            status,
            AgentStatus::Running
                | AgentStatus::Waiting
                | AgentStatus::Paused
                | AgentStatus::Sleeping
        ) && phase != TurnPhase::Parked
            && !compacting
            && !stalled
            && !live_never_started
    }

    pub fn resumed_provider_unreported(&self) -> bool {
        self.ended_at.is_none()
            && self.resumed_at.is_some()
            && crate::agents::spec_by_kind(self.kind.as_str())
                .is_some_and(|definition| definition.capabilities.reports_start_on_resume)
    }

    pub(crate) fn is_hibernating(&self) -> bool {
        self.hibernation_transition || self.hibernation.is_some()
    }

    pub(crate) fn wake_refused_until(&self, now: Timestamp) -> Option<Timestamp> {
        self.hibernation
            .as_ref()?
            .next_wake_at
            .filter(|next| *next > now)
    }

    pub fn is_provider_subagent(&self) -> bool {
        self.parent_agent_id.is_some() && self.launch_depth.is_none()
    }

    pub fn is_child_session(&self) -> bool {
        self.parent_agent_id.is_some()
    }

    pub fn current_model(&self) -> Option<&str> {
        self.context
            .as_ref()
            .and_then(|context| context.model_id.as_deref())
            .or(self.model.as_deref())
    }

    pub fn login_key(&self) -> LoginKey {
        LoginKey::new(self.kind.clone(), self.login.clone().unwrap_or_default())
    }

    pub fn launcher(&self) -> Option<(&AgentKind, &AgentSessionId)> {
        if self.is_launched_child() {
            return self
                .parent_agent_id
                .as_ref()
                .map(|id| (self.parent_agent_kind.as_ref().unwrap_or(&self.kind), id));
        }
        self.launched_by
            .as_ref()
            .map(|launcher| (&launcher.kind, &launcher.agent_id))
    }

    pub const LAUNCH_RESERVATION_OPEN: std::time::Duration = std::time::Duration::from_secs(120);

    pub fn stands(&self) -> bool {
        !self.agent_id.is_provisional() || self.launch_bound
    }

    pub fn is_starting(&self, now: Timestamp) -> bool {
        if !self.agent_id.is_provisional() || self.launch_bound || self.session_over() {
            return false;
        }
        let open_for =
            jiff::SignedDuration::try_from(Self::LAUNCH_RESERVATION_OPEN).unwrap_or_default();
        self.last_seen
            .saturating_add(open_for)
            .is_ok_and(|expires| now < expires)
    }

    pub fn session_over(&self) -> bool {
        self.ended_at.is_some()
            || (self.agent_id.is_provisional() && self.status == AgentStatus::Failed)
    }

    pub fn launch_key(&self) -> &AgentSessionId {
        self.launch_id.as_ref().unwrap_or(&self.agent_id)
    }

    pub(crate) fn identity_ids(&self) -> impl Iterator<Item = &AgentSessionId> {
        std::iter::once(&self.agent_id)
            .chain(self.launch_id.iter())
            .chain(&self.prior_launch_ids)
    }

    pub fn answers_to(&self, id: &AgentSessionId) -> bool {
        self.identity_ids().any(|identity| identity == id)
    }

    pub(crate) fn set_launch_id(&mut self, id: AgentSessionId) {
        if self.launch_id.as_ref() == Some(&id) {
            return;
        }
        self.prior_launch_ids.retain(|prior| prior != &id);
        if let Some(previous) = self.launch_id.replace(id) {
            self.prior_launch_ids.push(previous);
        }
    }

    pub fn launcher_is(&self, candidate: &AgentState) -> bool {
        self.launcher().is_some_and(|(kind, id)| {
            candidate.launch_id.as_ref() == Some(id)
                || (kind == &candidate.kind && candidate.answers_to(id))
        })
    }

    pub fn is_team_seat(&self) -> bool {
        self.team.as_deref().is_some_and(|team| !team.is_empty()) && !self.is_launched_child()
    }

    pub fn parent_is(&self, candidate: &AgentState) -> bool {
        self.parent_agent_id.as_ref().is_some_and(|id| {
            candidate.launch_id.as_ref() == Some(id)
                || (candidate.answers_to(id)
                    && self.parent_agent_kind.as_ref().unwrap_or(&self.kind) == &candidate.kind)
        })
    }

    pub fn is_compacting(&self, now: Timestamp) -> bool {
        self.compacting_since
            .is_some_and(|since| now.duration_since(since).as_secs() < COMPACTING_WINDOW_SECS)
    }

    pub fn compaction_unprompted(&self, now: Timestamp) -> bool {
        self.is_compacting(now) || self.compacted_since_prompt()
    }

    pub fn compacted_since_prompt(&self) -> bool {
        self.compacted_awaiting_prompt.is_some() && self.has_native_turn_started()
    }

    pub(crate) fn has_native_turn_started(&self) -> bool {
        super::spec_by_kind(self.kind.as_str())
            .is_some_and(|spec| spec.capabilities.native_signals.turn_started)
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn stub(kind: &str, id: &str, status: AgentStatus) -> Self {
        let now = Timestamp::now();
        let mut state = Self::seed(
            AgentKind::new_unchecked(kind),
            AgentSessionId::from(id),
            status,
            now,
        );
        state.name = Some(format!("{id}-name"));
        state.kind_ordinal = Some(1);
        state
    }

    fn activity_description(&self) -> Option<&str> {
        select_activity_description(
            self.context.as_ref(),
            self.description.as_deref(),
            self.task.as_deref(),
            self.first_prompt.as_deref(),
            self.prompt.as_deref(),
        )
    }

    pub fn activity_line(&self) -> Option<String> {
        self.activity_description()
            .and_then(single_line_description)
    }

    pub fn lifecycle(&self) -> LifecycleState {
        LifecycleState {
            status: self.status,
            phase: self.phase,
            compacting: self.compacting_since.is_some(),
        }
    }

    pub(crate) fn turn_ids(&self) -> PriorTurnIds<'_> {
        PriorTurnIds {
            started: self.started_turn_id.as_deref(),
            superseded: self.superseded_turn_id.as_deref(),
            closed: self.closed_turn_id.as_deref(),
        }
    }

    pub(crate) fn snapshot_transition(
        prior: Option<&LifecycleState>,
        signal: &LifecycleSignal,
    ) -> Transition {
        let mut next = prior.copied().unwrap_or(LifecycleState {
            status: AgentStatus::Idle,
            phase: TurnPhase::Idle,
            compacting: false,
        });
        let prior_status = next.status;
        next.status = match (signal, prior_status) {
            (LifecycleSignal::TurnStarted { .. }, _) => AgentStatus::Running,
            (LifecycleSignal::Registered, AgentStatus::Running | AgentStatus::Waiting) => {
                AgentStatus::Idle
            }
            _ => prior_status,
        };
        if next.status != prior_status {
            next.phase = if next.status == AgentStatus::Running {
                TurnPhase::Reasoning
            } else {
                TurnPhase::Idle
            };
        }
        Transition {
            next,
            kind: TransitionKind::Normal,
            compaction_closed: false,
            waiting_cleared: prior_status == AgentStatus::Waiting
                && next.status != AgentStatus::Waiting,
            opened_turn: next.status == AgentStatus::Running
                && !matches!(prior_status, AgentStatus::Running | AgentStatus::Waiting),
            ping: None,
        }
    }

    pub(crate) fn transition(
        prior: Option<&Self>,
        signal: &LifecycleSignal,
        mode: TransitionMode,
    ) -> Transition {
        if mode == TransitionMode::Snapshot {
            return Self::snapshot_transition(prior.map(Self::lifecycle).as_ref(), signal);
        }
        let stepped = lifecycle::step(
            prior.map(Self::lifecycle).as_ref(),
            prior
                .and_then(|agent| agent.open_ask.as_ref())
                .and_then(|ask| ask.native_key.as_deref()),
            prior.map(Self::turn_ids).unwrap_or_default(),
            signal,
        );
        let Some(prior) = prior else {
            return stepped;
        };
        let stale = matches!(stepped.kind, TransitionKind::Ignored { .. });
        let ping = match signal {
            LifecycleSignal::TurnStarted { .. } if !stale => ((prior.ping_turn
                || (prior.rests_in_lifecycle() && prior.compacting_since.is_none()))
                && mode == TransitionMode::KeepaliveEdge)
                .then_some(PingEdge::Open),
            LifecycleSignal::TurnEnded { turn_id, .. }
            | LifecycleSignal::TurnInterrupted { turn_id }
                if prior.ping_turn =>
            {
                let known_real = stale
                    || turn_id
                        .as_deref()
                        .is_some_and(|id| prior.started_turn_id.as_deref() == Some(id));
                Some(if known_real {
                    PingEdge::Report
                } else {
                    PingEdge::Close
                })
            }
            _ => None,
        };
        let Some(edge) = ping else {
            return stepped;
        };
        let kind = match (stale, edge) {
            (true, _) => stepped.kind,
            (false, PingEdge::Report) => TransitionKind::Ignored {
                reason: "turn report for a real turn while a cache keepalive is open",
            },
            (false, _) => TransitionKind::Ignored {
                reason: "cache keepalive turn",
            },
        };
        Transition {
            next: prior.lifecycle(),
            kind,
            compaction_closed: false,
            waiting_cleared: false,
            opened_turn: false,
            ping,
        }
    }

    pub(crate) fn rests_in_lifecycle(&self) -> bool {
        matches!(self.status, AgentStatus::Idle | AgentStatus::Success)
            || (self.status == AgentStatus::Running && self.phase == TurnPhase::Parked)
    }

    pub fn effective_status(&self, now: Timestamp) -> AgentStatus {
        let status = self.rested_status(now);
        if matches!(status, AgentStatus::Idle | AgentStatus::Success)
            && !self.pending_waits.is_empty()
        {
            AgentStatus::Sleeping
        } else {
            status
        }
    }

    pub(crate) fn unstopped_rest(&self) -> Option<Timestamp> {
        let rest = self.context.as_ref()?.latest_unstopped_rest()?;
        let worked_since_ping = |opened| {
            !self.ping_turn && self.last_activity > opened
                || self.recorded_main_request_at().is_some_and(|at| at <= rest)
        };
        self.ping_opened_at
            .is_none_or(|opened| rest < opened || worked_since_ping(opened))
            .then_some(rest)
    }

    pub(crate) fn recorded_main_request_at(&self) -> Option<Timestamp> {
        let recorded = self.context.as_ref()?.recorded_request_at?;
        (!self.ping_turn && self.pinged_at.is_none_or(|closed| recorded > closed))
            .then_some(recorded)
    }

    fn unrecorded_turn_request(&self) -> Option<Timestamp> {
        if self.ended_at.is_some() || self.is_hibernating() {
            return None;
        }
        let recorded = self.recorded_main_request_at()?;
        let rest = self.unstopped_rest();
        let at_rest = self.rests_in_lifecycle()
            || (matches!(self.status, AgentStatus::Running | AgentStatus::Waiting)
                && rest.is_some_and(|at| at > self.last_activity));
        (at_rest && recorded > self.last_activity && rest.is_none_or(|at| recorded > at))
            .then_some(recorded)
    }

    pub fn effective_last_activity(&self) -> Timestamp {
        self.unrecorded_turn_request().unwrap_or(self.last_activity)
    }

    fn resolved_status_phase(&self, now: Timestamp) -> (AgentStatus, TurnPhase) {
        if self.unrecorded_turn_request().is_some() {
            return (AgentStatus::Running, TurnPhase::Reasoning);
        }
        match WaitingResolution::resolve(
            self.status,
            self.context.as_ref(),
            self.last_activity,
            Some(self),
            now,
        ) {
            WaitingResolution::TurnEnded
            | WaitingResolution::Answered
            | WaitingResolution::InReview => (AgentStatus::Running, TurnPhase::Reasoning),
            WaitingResolution::NotWaiting
            | WaitingResolution::Interrupted
            | WaitingResolution::Held => (self.status, self.phase),
        }
    }

    pub fn provider_rest_observation(
        &self,
        decoded: &HookOutput,
        reported_at: Timestamp,
    ) -> Option<AgentLifecycleObservation> {
        let rest = decoded.provider_rest()?;
        let interrupts = self.rest_interrupts_turn(reported_at);
        let ends_parked = rest.ends_parked_turn() && self.rest_ends_parked_turn(reported_at);
        let clears_shells = self.rest_clears_background_shells(reported_at);
        if !interrupts && !ends_parked && !clears_shells {
            return None;
        }
        let signal = if interrupts {
            LifecycleSignal::TurnInterrupted { turn_id: None }
        } else if ends_parked {
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            }
        } else {
            LifecycleSignal::AskResolved { native_key: None }
        };
        let mut observation = AgentLifecycleObservation::new(Some(self.agent_id.clone()), signal);
        observation
            .transcript_path
            .clone_from(&self.transcript_path);
        observation.worktree_path.clone_from(&self.worktree_path);
        if clears_shells {
            observation.background_shells =
                Some(BackgroundShellReport::Snapshot { shells: Vec::new() });
        }
        Some(observation)
    }

    pub(crate) fn admits_provider_permission_ask(&self, observed_at: Timestamp) -> bool {
        self.ended_at.is_none() && self.rest_interrupts_turn(observed_at)
    }

    fn rest_interrupts_turn(&self, reported_at: Timestamp) -> bool {
        matches!(self.status, AgentStatus::Running | AgentStatus::Waiting)
            && self.phase != TurnPhase::Parked
            && reported_at > self.last_activity
    }

    fn rest_clears_background_shells(&self, reported_at: Timestamp) -> bool {
        !self.background_shells.is_empty() && reported_at > self.last_activity
    }

    fn rest_ends_parked_turn(&self, reported_at: Timestamp) -> bool {
        self.status == AgentStatus::Running
            && self.phase == TurnPhase::Parked
            && reported_at > self.last_activity
    }

    pub fn ends_turn_for_rimz(&self, at: Timestamp) -> bool {
        if self.ended_at.is_some() {
            return false;
        }
        let for_compaction = self
            .soft_compact
            .as_ref()
            .and_then(|mark| mark.continue_owed.as_ref())
            .is_some_and(|owed| owed.past_stop && owed.queued_at <= at);
        let for_stall = self.stall_interrupt.as_ref().is_some_and(|mark| {
            mark.queued_at <= at
                && self
                    .turn_started_at
                    .is_none_or(|started| started <= mark.queued_at)
                && mark.settled_at.is_none_or(|settled| at < settled)
        });
        for_compaction || for_stall
    }

    pub(crate) fn soft_compact_in_flight(&self) -> bool {
        let Some(owed) = self
            .soft_compact
            .as_ref()
            .and_then(|mark| mark.continue_owed.as_ref())
        else {
            return false;
        };
        let interrupted = self
            .context
            .as_ref()
            .and_then(|context| context.settle)
            .is_some_and(|settle| {
                settle.outcome == TurnSettleOutcome::Interrupted && settle.at > owed.queued_at
            });
        self.ended_at.is_none() && (owed.past_stop || !interrupted)
    }

    pub(crate) fn runs_background_work(&self) -> bool {
        !self.background_shells.is_empty() || !self.background_scripts.is_empty()
    }

    pub(crate) fn display_rest_status(&self, status: AgentStatus) -> AgentStatus {
        if !matches!(status, AgentStatus::Idle | AgentStatus::Success) {
            return status;
        }
        if self.soft_compact_in_flight()
            || self.runs_background_work()
            || self
                .pending_waits
                .iter()
                .any(|wait| wait.class == PendingWaitClass::Working)
        {
            return AgentStatus::Running;
        }
        if self
            .pending_waits
            .iter()
            .any(|wait| wait.class == PendingWaitClass::Sleeping)
        {
            return AgentStatus::Sleeping;
        }
        status
    }

    fn rested_status(&self, now: Timestamp) -> AgentStatus {
        let (mut status, mut phase) = (self.status, self.phase);
        let (context, activity) = (self.context.as_ref(), self.last_activity);
        match walk_rungs(
            Some(self),
            &mut status,
            &mut phase,
            context,
            activity,
            None,
            now,
        ) {
            Rung::Held | Rung::NativeWait => AgentStatus::Waiting,
            Rung::Decided(decided, _) => decided,
            Rung::Open => status,
        }
    }

    pub fn holds_open_turn(&self) -> bool {
        let context = self.context.as_ref();
        let (status, phase, activity) = match self.unrecorded_turn_request() {
            Some(request_at) => (AgentStatus::Running, TurnPhase::Reasoning, request_at),
            None => (self.status, self.phase, self.last_activity),
        };
        let settled = settled_outcome(status, context, activity);
        match status {
            AgentStatus::Running => {
                if matches!(
                    settled,
                    Some(TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed)
                ) {
                    return true;
                }
                self.budget_park.is_none()
                    && phase != TurnPhase::Parked
                    && active_turn_error(status, context, activity).is_none()
                    && !matches!(
                        settled,
                        Some(TurnSettleOutcome::Complete | TurnSettleOutcome::Interrupted)
                    )
            }
            AgentStatus::Waiting => self.is_asking(),
            AgentStatus::Idle
            | AgentStatus::Success
            | AgentStatus::Failed
            | AgentStatus::Paused
            | AgentStatus::Sleeping => false,
        }
    }

    pub(crate) fn is_asking(&self) -> bool {
        self.status == AgentStatus::Waiting
            && self.unrecorded_turn_request().is_none()
            && settled_outcome(self.status, self.context.as_ref(), self.last_activity)
                != Some(TurnSettleOutcome::Interrupted)
            && !waiting_turn_ended(self.context.as_ref(), self.last_activity)
    }

    pub(crate) fn is_focused_pair(&self, other: &Self) -> bool {
        self.kind == other.kind
            && (self.on_screen_at.is_some() || other.on_screen_at.is_some())
            && super::spec_by_kind(self.kind.as_str()).is_some_and(|definition| {
                definition.capabilities.same_pane_session
                    == super::SamePaneSessionPolicy::FollowLatest
            })
    }

    pub(crate) fn compare_same_pane_owner(&self, other: &Self) -> Ordering {
        let follows_latest = self.kind == other.kind
            && super::spec_by_kind(self.kind.as_str()).is_some_and(|definition| {
                definition.capabilities.same_pane_session
                    == super::SamePaneSessionPolicy::FollowLatest
            });
        if self.is_focused_pair(other) {
            let focus_order = other
                .is_asking()
                .cmp(&self.is_asking())
                .then_with(|| other.on_screen_at.cmp(&self.on_screen_at));
            if focus_order != Ordering::Equal {
                return focus_order;
            }
        }
        let open_turn_order = other.holds_open_turn().cmp(&self.holds_open_turn());
        if open_turn_order != Ordering::Equal {
            return open_turn_order;
        }
        let latest_registration =
            |left: &Self, right: &Self| match (left.registered_at, right.registered_at) {
                (Some(left), Some(right)) => right.cmp(&left),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            };
        if self.holds_open_turn() {
            if follows_latest {
                return latest_registration(self, other)
                    .then_with(|| other.last_activity.cmp(&self.last_activity))
                    .then_with(|| other.agent_id.cmp(&self.agent_id));
            }
            return (self.registered_at.is_none(), self.registered_at)
                .cmp(&(other.registered_at.is_none(), other.registered_at))
                .then_with(|| self.agent_id.cmp(&other.agent_id));
        }

        other
            .last_activity
            .cmp(&self.last_activity)
            .then_with(|| latest_registration(self, other))
            .then_with(|| {
                if follows_latest {
                    other.agent_id.cmp(&self.agent_id)
                } else {
                    self.agent_id.cmp(&other.agent_id)
                }
            })
    }

    pub fn actionable_blocking_ask(&self) -> Option<&OpenAsk> {
        self.open_ask
            .as_ref()
            .filter(|_| self.holds_open_turn() && self.is_awaiting_input())
    }

    pub fn actionable_asks(&self) -> impl Iterator<Item = (OpenAsk, AskDelivery)> + '_ {
        self.actionable_blocking_ask()
            .map(|ask| (ask.clone(), AskDelivery::Blocking))
            .into_iter()
            .chain(self.queued_asks.iter().map(|ask| {
                (
                    OpenAsk {
                        extra_questions: 0,
                        id: ask.id.clone(),
                        kind: AskKind::Question,
                        detail: Some(ask.detail.clone()),
                        native_key: Some(ask.native_key.clone()),
                        granted_mode: None,
                        permission_tool: None,
                        plan_excerpt: None,
                        since: ask.since,
                    },
                    AskDelivery::Async,
                )
            }))
            .chain(
                self.raised_ask
                    .iter()
                    .filter(|_| self.ended_at.is_none())
                    .map(|ask| {
                        (
                            OpenAsk {
                                extra_questions: 0,
                                id: ask.ask_id.clone(),
                                kind: AskKind::Question,
                                detail: ask.detail(),
                                native_key: None,
                                granted_mode: None,
                                permission_tool: None,
                                plan_excerpt: None,
                                since: ask.since(),
                            },
                            AskDelivery::Raised,
                        )
                    }),
            )
    }

    pub fn is_awaiting_input(&self) -> bool {
        if self.permission_settled() {
            return false;
        }
        let settled = settled_outcome(self.status, self.context.as_ref(), self.last_activity);
        let ask_reserves = self
            .open_ask
            .as_ref()
            .is_some_and(|ask| ask.native_key.is_some())
            || self
                .waiting_since
                .is_some_and(|waiting_since| self.last_activity <= waiting_since);
        if self.status == AgentStatus::Waiting
            && self.unrecorded_turn_request().is_none()
            && waiting_turn_ended(self.context.as_ref(), self.last_activity)
        {
            return ask_reserves
                && !matches!(
                    self.mode,
                    Some(
                        super::PermissionMode::Auto
                            | super::PermissionMode::AutoApprove
                            | super::PermissionMode::Yolo
                    )
                )
                && settled != Some(TurnSettleOutcome::Interrupted);
        }
        matches!(
            settled,
            Some(TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed)
        ) || (self.is_asking() && ask_reserves)
    }

    pub(crate) fn permission_settled(&self) -> bool {
        self.status == AgentStatus::Waiting
            && waiting_permission_settled(self, self.context.as_ref())
    }

    fn auto_reviewed_permission(&self) -> Option<&OpenAsk> {
        self.open_ask.as_ref().filter(|ask| {
            ask.kind == AskKind::Permission
                && matches!(
                    self.mode,
                    Some(super::PermissionMode::Auto | super::PermissionMode::AutoApprove)
                )
                && super::registry::spec_by_kind(self.kind.as_str())
                    .is_some_and(|spec| spec.capabilities.permission_before_auto_review)
        })
    }

    pub fn permission_review_until(&self) -> Option<Timestamp> {
        let ask = self.auto_reviewed_permission()?;
        if !self.is_awaiting_input() {
            return None;
        }
        ask.since
            .checked_add(std::time::Duration::from_secs(
                PERMISSION_REVIEW_WINDOW_SECS,
            ))
            .ok()
    }

    pub fn is_reviewing_permission(&self, now: Timestamp) -> bool {
        self.permission_review_until()
            .is_some_and(|until| now < until)
    }

    pub fn settleable_permission_since(&self) -> Option<Timestamp> {
        self.auto_reviewed_permission()
            .filter(|ask| ask.native_key.is_none())
            .map(|ask| ask.since)
    }

    pub fn attention_ask(&self, now: Timestamp) -> Option<&OpenAsk> {
        self.open_ask.as_ref().filter(|_| {
            self.holds_open_turn() && self.is_awaiting_input() && !self.is_reviewing_permission(now)
        })
    }

    pub fn displayed_turn_error(
        &self,
        now: Timestamp,
    ) -> Option<(TurnErrorClass, &AgentTurnError)> {
        let (status, _) = self.resolved_status_phase(now);
        let error = display_turn_error(
            status,
            self.context.as_ref(),
            self.effective_last_activity(),
            self.turn_started_at,
        )?;
        Some((error.class, error))
    }

    pub fn rowless_status(
        &self,
        demotion: &super::ParkDemotion,
        now: Timestamp,
    ) -> (AgentStatus, TurnPhase) {
        let (status, phase, _) = self.rowless_card(demotion, now);
        (status, phase)
    }

    pub(crate) fn no_request_alert(
        &self,
        status: AgentStatus,
        now: Timestamp,
        no_request_after_secs: u32,
    ) -> Option<(Timestamp, String)> {
        unrequested_turn_alert(self, status, now, no_request_after_secs)
            .map(|raised_at| (raised_at, no_request_label(no_request_after_secs)))
    }

    pub(crate) fn raised_ask_overlay_at(&self, ask: &RaisedAsk) -> Timestamp {
        let opened_at = ask.since();
        let marker = settled_marker(self.status, self.context.as_ref(), self.last_activity)
            .map(|settle| settle.at);
        let rested_at = self.turn_ended_at.max(marker);
        opened_at.max(rested_at.unwrap_or(opened_at))
    }

    pub fn rowless_card(
        &self,
        demotion: &super::ParkDemotion,
        now: Timestamp,
    ) -> (AgentStatus, TurnPhase, Option<String>) {
        use AgentStatus::{Failed, Idle, Running, Sleeping, Success, Waiting};
        let left_model = self.budget_park.is_none() && demotion.left_model(self, now);
        let failed = self.displayed_turn_error(now).filter(|(class, _)| {
            !left_model && (!class.pauses_turn() || demotion.is_spent(self, *class))
        });
        let (status, phase, label) = if let Some((_, error)) = failed {
            (Failed, TurnPhase::Idle, Some(turn_error_words(error)))
        } else {
            let (mut open, mut open_phase) = (self.status, self.phase);
            let rung = walk_rungs(
                Some(self),
                &mut open,
                &mut open_phase,
                self.context.as_ref(),
                self.last_activity,
                None,
                now,
            );
            let (rested, label) = match rung {
                Rung::Held | Rung::NativeWait => (Waiting, None),
                Rung::Decided(_, RungLabel::TurnError(_)) if left_model => {
                    let left = matches!(open, Running | Failed);
                    (if left { Idle } else { open }, None)
                }
                Rung::Decided(status, RungLabel::TurnError(error)) => {
                    (status, Some(turn_error_words(error)))
                }
                Rung::Decided(status, RungLabel::Budget(park)) => (status, Some(park.label())),
                Rung::Decided(status, _) => (status, None),
                Rung::Open => (open, None),
            };
            let status = self.display_rest_status(rested);
            let keeps_phase = (status == Running && rested == Running)
                || (matches!(status, Running | Success | Sleeping)
                    && open_phase == TurnPhase::Parked);
            let phase = if keeps_phase {
                open_phase
            } else {
                TurnPhase::Idle
            };
            (status, phase, label)
        };
        match demotion.refused(self, status, now) {
            Some(refusal) => (
                AgentStatus::Failed,
                TurnPhase::Idle,
                refusal.map(str::to_owned).or(label),
            ),
            None => (status, phase, label),
        }
    }

    pub(crate) fn quiet_since(&self) -> Timestamp {
        quiet_since(self, self.last_activity)
    }

    pub(crate) fn nested_child_verdict(
        &self,
        agents: &[AgentState],
        demotion: &super::ParkDemotion,
        now: Timestamp,
        stalled_after_secs: u32,
        no_request_after_secs: u32,
    ) -> NestedChildVerdict {
        let mut visiting = vec![(&self.kind, &self.agent_id)];
        self.nested_child_verdict_inner(
            agents,
            demotion,
            now,
            stalled_after_secs,
            no_request_after_secs,
            &mut visiting,
        )
    }

    fn nested_child_verdict_inner<'a>(
        &'a self,
        agents: &'a [AgentState],
        demotion: &super::ParkDemotion,
        now: Timestamp,
        stalled_after_secs: u32,
        no_request_after_secs: u32,
        visiting: &mut Vec<(&'a AgentKind, &'a AgentSessionId)>,
    ) -> NestedChildVerdict {
        let live_card = (self.is_launched_child() && self.ended_at.is_none())
            .then(|| self.rowless_card(demotion, now));
        let no_request = live_card.as_ref().and_then(|(status, ..)| {
            self.no_request_alert(*status, now, no_request_after_secs)
                .map(|(_, label)| label)
        });
        let silence = no_request
            .is_none()
            .then(|| {
                self.silent_child_inner(
                    agents,
                    demotion,
                    now,
                    stalled_after_secs,
                    no_request_after_secs,
                    visiting,
                )
            })
            .flatten();
        let (status, phase, turn_error_label) = if let Some(label) = no_request {
            (AgentStatus::Waiting, TurnPhase::Idle, Some(label))
        } else if let Some(silence) = silence {
            match silence {
                ChildSilence::Stalled(secs, _) => (
                    AgentStatus::Failed,
                    TurnPhase::Idle,
                    Some(format!(
                        "silent {}",
                        crate::utils::time::format_duration_coarse(secs as i64)
                    )),
                ),
                ChildSilence::Paused => match demotion.refused(self, AgentStatus::Paused, now) {
                    Some(refusal) => (
                        AgentStatus::Failed,
                        TurnPhase::Idle,
                        refusal.map(str::to_owned),
                    ),
                    None => (AgentStatus::Paused, TurnPhase::Idle, None),
                },
            }
        } else if let Some((status, phase, label)) = live_card {
            if raised_ask_lifts(status, phase, self.raised_ask.as_ref()).is_some() {
                (AgentStatus::Waiting, TurnPhase::Idle, label)
            } else {
                (status, phase, label)
            }
        } else if self.is_launched_child() {
            (self.status, self.phase, None)
        } else {
            (self.display_rest_status(self.status), self.phase, None)
        };
        let kept = self.kept_verdict.filter(|_| {
            self.is_launched_child()
                && self.status == AgentStatus::Idle
                && status == AgentStatus::Idle
        });
        let (status, finished_at) = kept.map_or((status, self.finished_at), |kept| {
            (kept.status, kept.finished_at)
        });
        let rested_at = if self.is_launched_child() {
            kept.and_then(|kept| kept.finished_at)
                .or_else(|| self.rest_instant())
        } else {
            self.rest_instant().or(Some(self.last_activity))
        };
        NestedChildVerdict {
            status,
            phase,
            turn_error_label,
            stalled: matches!(silence, Some(ChildSilence::Stalled(..))),
            compacting: self.is_compacting(now) || self.soft_compact_in_flight(),
            finished_at,
            rested_at,
        }
    }

    fn child_activity_lift_inner<'a>(
        &'a self,
        agents: &'a [AgentState],
        demotion: &super::ParkDemotion,
        now: Timestamp,
        stalled_after_secs: u32,
        no_request_after_secs: u32,
        visiting: &mut Vec<(&'a AgentKind, &'a AgentSessionId)>,
    ) -> ChildActivityLift {
        let mut lift = ChildActivityLift::default();
        for child in agents {
            if child.ended_at.is_some() || !child.parent_is(self) {
                continue;
            }
            let key = (&child.kind, &child.agent_id);
            if visiting.contains(&key) {
                continue;
            }
            visiting.push(key);
            let (current, effective_status) = if child.is_launched_child() {
                let verdict = child.nested_child_verdict_inner(
                    agents,
                    demotion,
                    now,
                    stalled_after_secs,
                    no_request_after_secs,
                    visiting,
                );
                let at_rest = child.is_at_rest(
                    verdict.status,
                    verdict.phase,
                    verdict.compacting,
                    verdict.stalled,
                    verdict.finished_at,
                );
                let prior_turn = at_rest
                    && self.user_turn_started_at.is_some_and(|started| {
                        verdict.rested_at.is_some_and(|rest| started > rest)
                    });
                (!prior_turn, verdict.status)
            } else {
                let silence = child.silent_child_inner(
                    agents,
                    demotion,
                    now,
                    stalled_after_secs,
                    no_request_after_secs,
                    visiting,
                );
                let prior_turn = self
                    .user_turn_started_at
                    .is_some_and(|started| started > child.last_activity);
                let effective_status = match silence {
                    Some(ChildSilence::Stalled(..)) => AgentStatus::Failed,
                    Some(ChildSilence::Paused) => AgentStatus::Paused,
                    None => child.display_rest_status(child.effective_status(now)),
                };
                (!prior_turn, effective_status)
            };
            visiting.pop();

            if !current {
                continue;
            }
            if effective_status == AgentStatus::Running {
                lift.has_live_child = true;
            } else if effective_status == AgentStatus::Waiting {
                lift.has_waiting_child = true;
            }
            let child_activity = child.effective_last_activity();
            lift.freshest_activity = Some(
                lift.freshest_activity
                    .map_or(child_activity, |prev| prev.max(child_activity)),
            );
        }
        lift
    }

    pub(crate) fn silent_child_for(
        &self,
        agents: &[AgentState],
        demotion: &super::ParkDemotion,
        now: Timestamp,
        stalled_after_secs: u32,
        no_request_after_secs: u32,
    ) -> Option<ChildSilence> {
        let mut visiting = Vec::new();
        self.silent_child_inner(
            agents,
            demotion,
            now,
            stalled_after_secs,
            no_request_after_secs,
            &mut visiting,
        )
    }

    fn silent_child_inner<'a>(
        &'a self,
        agents: &'a [AgentState],
        demotion: &super::ParkDemotion,
        now: Timestamp,
        stalled_after_secs: u32,
        no_request_after_secs: u32,
        visiting: &mut Vec<(&'a AgentKind, &'a AgentSessionId)>,
    ) -> Option<ChildSilence> {
        if self.parent_agent_id.is_none()
            || self.ended_at.is_some()
            || self.displayed_turn_error(now).is_some()
        {
            return None;
        }
        let (status, _) = self.resolved_status_phase(now);
        let cause = match self.effective_status(now) {
            AgentStatus::Running => ChildStall::MidTurn,
            AgentStatus::Idle
                if status == AgentStatus::Idle
                    && self.is_launched_child()
                    && self.prompt.is_some()
                    && self.last_prompt_at.is_none()
                    && self.turn_ended_at.is_none() =>
            {
                ChildStall::NeverStarted
            }
            _ => return None,
        };
        let own_quiet = self.quiet_since();
        let mut silent_secs = now.duration_since(own_quiet).as_secs();
        if silent_secs < i64::from(stalled_after_secs) {
            return None;
        }
        if cause == ChildStall::MidTurn && self.is_launched_child() {
            let key = (&self.kind, &self.agent_id);
            let pushed = if visiting.contains(&key) {
                false
            } else {
                visiting.push(key);
                true
            };
            let lift = self.child_activity_lift_inner(
                agents,
                demotion,
                now,
                stalled_after_secs,
                no_request_after_secs,
                visiting,
            );
            if pushed {
                visiting.pop();
            }
            if lift.has_live_child || lift.has_waiting_child {
                return None;
            }
            if let Some(freshest) = lift.freshest_activity
                && freshest > own_quiet
            {
                silent_secs = now.duration_since(freshest).as_secs();
                if silent_secs < i64::from(stalled_after_secs) {
                    return None;
                }
            }
        }
        if cause == ChildStall::MidTurn && demotion.window_spent(&self.login_key()) {
            return Some(ChildSilence::Paused);
        }
        Some(ChildSilence::Stalled(silent_secs as u64, cause))
    }

    pub fn displayed_turn_error_label(&self, now: Timestamp) -> Option<String> {
        self.displayed_turn_error(now)
            .map(|(_, error)| turn_error_words(error))
    }

    pub(crate) fn effective_retired_reading(&self) -> RetiredReadings {
        if !self.retired_reading.is_empty() {
            return self.retired_reading;
        }
        self.retired_context_tokens
            .and_then(RetiredReading::from_occupancy_tokens)
            .map(RetiredReadings::from_one)
            .unwrap_or_default()
    }

    pub fn attach_context(&mut self, context: Option<AgentContext>) {
        self.context = context;
        let retired = self.effective_retired_reading();
        let compacted_unmeasured = self.compacted_unmeasured;
        let compacted_at = self.compacted_at;
        if let Some(context) = self.context.as_mut() {
            context.retire_readings(retired, compacted_unmeasured, compacted_at);
        }
    }

    pub(crate) fn joined_context_reading(&self) -> Option<JoinedContextReading> {
        join_context_readings(
            self.context.as_ref(),
            &self.usage,
            self.effective_retired_reading(),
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
            .or_else(|| {
                super::context::ResolvedContextLimits::default_window(self.kind.as_str())
                    .filter(|window| *window > 0)
            })
    }

    pub fn context_fill(&self) -> Option<ContextFill> {
        let reading = self.joined_context_reading()?;
        let sidecar_window = self
            .context
            .as_ref()
            .and_then(|context| context.tokens.as_ref())
            .and_then(|tokens| tokens.context_window_size);
        let default_window =
            super::context::ResolvedContextLimits::default_window(self.kind.as_str());
        ContextFill::from_joined(
            reading,
            sidecar_window,
            self.usage.context_window,
            default_window,
        )
    }

    pub(crate) fn projected_context_and_usage(&self) -> (Option<AgentContext>, AgentUsageSummary) {
        let retired = self.effective_retired_reading();
        let mut usage = self.usage.clone();
        if !retired.is_empty()
            && let Some(reading) = usage.reading()
        {
            match retired.filter_reading(reading) {
                None => usage.clear_reading(),
                Some(filtered) if filtered != reading => {
                    usage.write_reading(filtered);
                }
                Some(_) => {}
            }
        }
        let mut context = self.context.clone();
        if !retired.is_empty()
            && let Some(context) = context.as_mut()
        {
            context.retire_readings(retired, self.compacted_unmeasured, self.compacted_at);
        }
        (context, usage)
    }

    pub fn native_compaction(&self) -> Option<super::registry::NativeCompaction> {
        super::context::ResolvedContextLimits::for_kind(
            self.kind.as_str(),
            self.context_window(),
            self.record.as_ref().and_then(|record| record.auto_compact),
            self.usage.context_capacity,
            self.context.as_ref(),
        )
        .compaction
    }
}

pub fn single_line_description(value: &str) -> Option<String> {
    single_line_prefix(value, usize::MAX)
}

pub(crate) fn question_sentence(text: &str) -> &str {
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        if matches!(ch, '.' | '!' | '?')
            && chars.peek().is_none_or(|(_, next)| next.is_whitespace())
        {
            let end = at + ch.len_utf8();
            if ch == '?' {
                return text[start..end].trim();
            }
            start = end;
        }
    }
    text
}

fn single_line_prefix(value: &str, max_chars: usize) -> Option<String> {
    let mut out = String::with_capacity(value.len().min(max_chars));
    let mut chars = 0;
    let mut pending_space = false;
    for ch in value.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        let width = usize::from(pending_space) + 1;
        if chars + width > max_chars {
            break;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
        chars += width;
    }
    (!out.is_empty()).then_some(out)
}

pub fn usable_description(value: &str) -> bool {
    value
        .chars()
        .any(|ch| !ch.is_whitespace() && !ch.is_control())
        && !looks_like_control_text(value)
}

fn looks_like_control_text(value: &str) -> bool {
    let trimmed = value.trim_start();
    crate::agents::CONTROL_TAG_PREFIXES
        .iter()
        .any(|tag| trimmed.starts_with(tag))
}

fn session_name_is_prompt_prefix(value: &str, prompt: Option<&str>) -> bool {
    let Some(value) = single_line_description(value) else {
        return false;
    };
    prompt
        .and_then(single_line_description)
        .is_some_and(|prompt| prompt.starts_with(&value))
}

pub(crate) fn select_activity_description<'a>(
    context: Option<&'a AgentContext>,
    description: Option<&'a str>,
    task: Option<&'a str>,
    first_prompt: Option<&'a str>,
    prompt: Option<&'a str>,
) -> Option<&'a str> {
    context
        .and_then(|context| context.session_name.as_deref())
        .filter(|value| usable_description(value))
        .filter(|value| !session_name_is_prompt_prefix(value, first_prompt.or(prompt)))
        .or_else(|| {
            context
                .and_then(|context| context.session_preview.as_deref())
                .filter(|value| usable_description(value))
        })
        .or_else(|| description.filter(|value| usable_description(value)))
        .or_else(|| task.filter(|value| usable_description(value)))
        .or_else(|| first_prompt.filter(|value| usable_description(value)))
        .or_else(|| prompt.filter(|value| usable_description(value)))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NestedChildVerdict {
    pub(crate) status: AgentStatus,
    pub(crate) phase: TurnPhase,
    pub(crate) turn_error_label: Option<String>,
    pub(crate) stalled: bool,
    pub(crate) compacting: bool,
    pub(crate) finished_at: Option<Timestamp>,
    pub(crate) rested_at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ChildActivityLift {
    has_live_child: bool,
    has_waiting_child: bool,
    freshest_activity: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildSilence {
    Stalled(u64, ChildStall),
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildStall {
    MidTurn,
    NeverStarted,
}

pub(crate) fn degraded_subagent_label(agent_id: &str) -> String {
    let short = agent_id.split('-').next().unwrap_or(agent_id);
    let short = short.get(..8).unwrap_or(short);
    if short.is_empty() {
        "subagent".to_owned()
    } else {
        format!("subagent {short}")
    }
}

#[cfg(test)]
mod tests;
