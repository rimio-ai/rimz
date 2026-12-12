//! Agent rollup state, displayed-status projections, and context severity.
//!
//! This is the provider-agnostic model the store reducer writes and the
//! sidebar projects. The rollup itself lives with the agent integration layer.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agent_activity::ToolRepeat;
use crate::ids::{AgentKind, AgentSessionId, AskId, LoginKey, LoginName, MessageId};
use crate::pane::{PaneRef, RuntimeOwner};

use super::background_script::BackgroundScript;
use super::background_shell::{BackgroundShell, BackgroundShellReport};
use super::context::{
    AgentContext, AgentTokenUsage, AgentTurnError, SignIn, TurnErrorClass, TurnSettle,
    TurnSettleOutcome,
};
use super::hook_types::HookOutput;
use super::lifecycle::{
    self, AskKind, LifecycleSignal, LifecycleState, PingEdge, PriorTurnIds, Transition,
    TransitionKind, TurnPhase,
};
use super::observation::{AgentLifecycleObservation, AgentUsageSummary};

/// Durable identity and summary for the blocking prompt currently owning an
/// agent's input, including its extra-question count. Full questions and options
/// stay in the transcript and join by `id`; this is the authoritative openness record.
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
    /// Normalized permission mode reported by the provider on the hook that
    /// opened this ask. Absent when the hook omits it, reports a mode outside
    /// RimZ's permission modes, or on older snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_mode: Option<crate::agents::PermissionMode>,
    pub since: Timestamp,
}

/// A question that remains actionable without owning the agent's input.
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
    /// When the ask began waiting on the user: its open, else its raise.
    pub fn since(&self) -> Timestamp {
        self.opened_at.unwrap_or(self.raised_at)
    }

    /// The card line: the brief whole, collapsed and capped at 160 characters; without one, the
    /// first question sentence of `text`, otherwise its first non-blank line, likewise capped.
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

/// Read-side park projection carried in snapshots and agent inspection JSON.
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
    /// Enrich-only window of a later binding reset, when it differs from this park's window.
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

/// A pending `stop --when-idle` request for this session, read from the idle-stop record. Never
/// folded from the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleStop {
    pub after_secs: u64,
    pub requested_at: Timestamp,
    /// The requesting agent's handle; absent for a user shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
}

/// A session's pending idle stop as enrichment projects it: the request, and when it falls due
/// while the agent rests and its clock runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingIdleStop {
    #[serde(flatten)]
    pub stop: IdleStop,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<Timestamp>,
}

impl PendingIdleStop {
    /// `after 3m idle`, then `, due` or `, in 2m` while the rest clock runs.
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

/// One pending wake aimed at this session, projected from the loop catalog or launched runs during
/// enrichment. Never folded from the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWait {
    pub name: String,
    pub trigger: PendingWaitTrigger,
    pub armed_at: Option<Timestamp>,
    pub class: PendingWaitClass,
}

/// Whether a pending wake represents in-flight work, an external wake, or only an owed report.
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
    /// A launched child or peer turn; the wait name is its handle and armed_at is the run start.
    Subagent {
        active_at: Timestamp,
        /// The awaited agent's row in the same snapshot; absent from a wait projected
        /// before the field existed.
        #[serde(default)]
        target: Option<PendingWaitTarget>,
        #[serde(default)]
        deadline_at: Option<Timestamp>,
        /// Terminal status of a run no digest has carried yet; absent while running.
        #[serde(default)]
        settled: Option<String>,
    },
    /// An agent-launched team; the wait name is its instance and armed_at is the run start.
    Team {
        #[serde(default)]
        stage: Option<String>,
    },
    /// A workflow run this agent started without `--detach`, owed its report; the wait name is
    /// the run id and armed_at is the run's creation.
    Workflow {
        workflow: String,
    },
    Timer {
        due: Timestamp,
        #[serde(default)]
        delay: Option<String>,
    },
    /// A shell's command, with the label it was armed with.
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

/// The row a `Subagent` wait awaits, keyed as the snapshot keys its rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingWaitTarget {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
}

impl PendingWait {
    /// The waiting-for-work card's sentence: `wakes in 12m`, `wakes now`, `wakes after cargo test`,
    /// `wakes when app.log changes`, or `wakes on pr.merged`.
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
    /// The command that lists and cancels this wait: `shell` for a command, `watch` for a wait
    /// armed as a watch. None for a launched agent, team, or workflow run, whose wait RimZ
    /// projects from its run and no `rimz watch` row holds.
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

    /// The wait's headline, without its kind word or detail. A timer's armed `delay` is not shown.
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
                |status| format!("{status}, reporting"),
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

    /// The command on one line, an absolute program path cut to its basename
    /// and every other token kept, separate from the headline.
    pub(crate) fn detail(&self) -> Option<String> {
        match self {
            Self::Command { command, .. } => {
                single_line_description(&crate::proc::command::command_program_basename(command))
            }
            _ => None,
        }
    }
}

/// One hour: the shared ceiling for attention heat and breath tempo, and the
/// default inactive window below which a card sinks beneath live work.
pub const ATTENTION_AGE_CEILING_SECS: i64 = 3_600;

/// Enrich-only projection of the durable hibernation record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hibernation {
    pub frozen_at: Timestamp,
    pub reclaimed_bytes: u64,
    #[serde(default)]
    pub step: u32,
    #[serde(default)]
    pub wake_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unloaded_at: Option<Timestamp>,
}

impl Hibernation {
    /// Whether this agent is held in the unloaded hibernation stage (provider stopped).
    pub(crate) fn is_unloaded(&self) -> bool {
        self.unloaded_at.is_some()
    }
}

/// Agent status as the sidebar reads it. The first five are the lifecycle
/// rollup the agent owns and RimZ observes; `Paused` and `Sleeping` are
/// RimZ-derived projections, never emitted by a hook. They live in the one
/// status enum so they share the cockpit tally,
/// ranking, and glyph machinery the lifecycle states flow through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Running,
    Waiting,
    Idle,
    Success,
    /// Set both for an errored turn on a live session and for a launch that
    /// failed (`AgentLaunchState::Failed`), so a predicate meant for only one
    /// of them reads more than the status.
    Failed,
    /// Parked because this agent stopped on a provider limit or budget cap.
    /// Attention-class but non-actionable: there is nothing to do until the
    /// provider recovers or its window resets. Projected from a `Running` or
    /// `Failed` status (or from a budget park), never reported by the agent.
    Paused,
    /// Resting on a timer, signal, condition, or file watch for display;
    /// operational reads include every pending one-shot wake.
    /// Projected from `pending_waits`, never reported by a hook.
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

    /// Attention-class: a human may want this row. `Waiting` and `Failed` are
    /// actionable; `Paused` is attention-class but parked. The
    /// group inactivity rule uses the full set; in-group ranking, the triage
    /// key and heat-breath use the actionable subset
    /// ([`Self::is_actionable`]). Dispatch sites delegate to these predicates
    /// rather than re-matching the enum.
    pub fn is_attention(self) -> bool {
        matches!(self, Self::Waiting | Self::Failed | Self::Paused)
    }

    /// The actionable subset of [`Self::is_attention`] — a read `?`/`!` the
    /// `␣` triage key jumps to after unread rows, the heat-breath escalates,
    /// and the per-worktree cap never hides. Excludes the parked `Paused`,
    /// which wants the provider or rate-limit window to recover.
    pub fn is_actionable(self) -> bool {
        matches!(self, Self::Waiting | Self::Failed)
    }

    /// Rows that deserve one human look before returning to the read queue:
    /// attention-class states plus a finished result.
    pub fn needs_a_look(self) -> bool {
        self.is_attention() || matches!(self, Self::Success)
    }
}

/// Whether an agent has finished a turn, the question every wait on an
/// interactive agent asks. Distinct from the delivery gate: a sleeping agent
/// or one that never opened a turn may receive a message, but has not finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnCompletion {
    Open,
    Completed,
    Failed,
}

impl TurnCompletion {
    /// Decide from an effective status and the current turn's start stamp.
    /// `Idle`/`Success` without a stamp is a promptless launch or registration that never opened a
    /// turn. A prompted launch stamps the clock at launch, and registration restamps it, so a stamp
    /// alone does not prove a first turn ran.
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

/// The context meter's four-tier severity ramp — calm → yellow → amber → red.
/// Classified once ([`ContextSeverity::classify`]) from the configured
/// `[theme.display.context_meter]` bands and stamped on each agent's sidebar row where the
/// config is folded onto the snapshot, so the renderer's color ramp and future
/// notification hooks read one verdict instead of re-deriving it. Ordered, so a threshold reads
/// `severity >= Amber`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSeverity {
    Calm,
    Yellow,
    Amber,
    Red,
}

impl ContextSeverity {
    /// The worse of the fill-percentage ramp and the absolute-token overlay,
    /// each tier entered at its configured inclusive lower bound. The `green`
    /// stop is where the Yellow tier starts warming; `amber` and `red` enter at
    /// their named stops. A large-window model calm by percentage still climbs
    /// by sheer volume.
    /// Checked worst-first, so a misordered user config degrades to the
    /// highest matching tier.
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

/// Whether a `running` agent has gone silent past `stalled_after_secs`. Only
/// `running` can stall: every other status is terminal, idle, or already an
/// attention state. The sidebar projects a stalled agent to the attention
/// bucket so a wedged agent becomes actionable instead of a frozen spinner.
/// "Activity" is the per-tool heartbeat the snapshot folds into
/// `last_activity` (see [`crate::agent_activity`]): own-session agents advance
/// it on completed tools; native children also advance it on child-keyed hooks,
/// including pre-tool events. Cadence depends on the provider. An agent that
/// completes no tool and crosses no turn boundary for the whole window — one
/// long-running tool, or a genuine wedge — is surfaced as `!` so it becomes
/// actionable. The escalation self-heals: the next heartbeat readvances
/// `last_activity`, [`is_stalled`] goes false, and the row leaves attention on
/// the following snapshot with no human action. On a row, the clock is the card agent's
/// [`quiet_since`], the one a child's silence check takes too, so a menu or wait answered past the
/// window restarts silence from the request or wait release instead of stalling immediately.
///
/// A `running` agent that has merely delegated to subagents is *not* stalled — its work is the
/// children's heartbeats, not its own — so the projection caller suppresses this while a child
/// holds its delegated turn (see the sidebar's "waiting for subagents" derivation). A silent native
/// or launched child no longer holds it; the child silence predicate also covers a prompted
/// launched child whose first turn never started, without widening this root-row rule. A clean turn
/// parked on background work settles to success in the sidebar projection before this predicate
/// becomes relevant.
fn is_stalled(
    status: AgentStatus,
    last_activity: Timestamp,
    now: Timestamp,
    stalled_after_secs: u32,
) -> bool {
    status == AgentStatus::Running
        && now.duration_since(last_activity).as_secs() >= i64::from(stalled_after_secs)
}

/// When a `running` turn that has reached no model past `no_request_after_secs` raised its
/// alert: the turn start plus the window, a fixed instant, so the user's focus receipt from
/// typing the prompt does not swallow the alert and a later look at the pane clears it. A
/// provider writing no request-start record, or one below the version its kind declares
/// ([`RequestStartRecord::covers`](crate::agents::definition::RequestStartRecord::covers)),
/// never raises it; nor does a provider-native child, whose requests are not the main
/// thread's. Each progress input is named, never `last_activity` alone: a request record
/// for this turn ([`open_turn_request`]), a root tool, or a compaction since the turn
/// opened, or a compaction still inside its window. A live child or a delegated wait holds
/// the turn at the rung walk.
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

/// The card sentence of an [`unrequested_turn_alert`], on a row and a nested child's line.
fn no_request_label(after_secs: u32) -> String {
    let after = crate::utils::time::format_duration_compact(std::time::Duration::from_secs(
        u64::from(after_secs),
    ));
    format!("sent no request to the model {after} after the prompt; look at its pane")
}

/// Whether `agent`'s provider writes a request-start record at its version.
fn records_request_starts(agent: &AgentState) -> bool {
    let version = agent
        .context
        .as_ref()
        .and_then(|context| context.agent_version.as_deref());
    crate::agents::spec_by_kind(agent.kind.as_str())
        .is_some_and(|spec| spec.capabilities.request_start_record.covers(version))
}

/// The provider's request record that belongs to `agent`'s open turn, for a kind that
/// [records request starts](records_request_starts). A prompt landing on a turn still open
/// (a steer) and a child's start restamp the turn start while that turn's request runs on,
/// and the fold keeps the turn's close (and its carry) at the turn before, so a request since
/// the latest close before the turn opened counts for it: a turn's or a keep-warm ping's,
/// whose own request the fold leaves newer than the turn's close, a rest the provider's own
/// records showed with no `Stop`
/// ([`AgentContext::latest_unstopped_rest`](crate::agents::AgentContext::latest_unstopped_rest)),
/// or registration before any of them. A ping closing inside the open turn bounds nothing,
/// so its request holds the turn as the turn's would.
fn open_turn_request(agent: &AgentState) -> Option<Timestamp> {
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

/// The latest hookless wait release known for `agent`: the asking cell's completion while a
/// permission proof answers its open settleable ask, or `AgentContext::wait_released_at`
/// (stamped when a waiting settle marker leaves the sidecar or when a watched local-session
/// `Waiting` observation ends on a sidebar producer pass).
fn wait_released_at(agent: &AgentState) -> Option<Timestamp> {
    let context = agent.context.as_ref()?;
    waiting_permission_settled_at(agent, Some(context)).max(context.wait_released_at)
}

/// The latest of `last_activity`, the request `agent`'s provider recorded for its open turn
/// ([`open_turn_request`]), and its latest hookless wait release ([`wait_released_at`]): the
/// clock a row's stall rung and a child's silence check share. A recorded request and a
/// released wait are progress the hooks never saw, so a menu or wait answered past the stall
/// window restarts silence from that moment instead of stalling immediately.
fn quiet_since(agent: &AgentState, last_activity: Timestamp) -> Timestamp {
    [open_turn_request(agent), wait_released_at(agent)]
        .into_iter()
        .flatten()
        .fold(last_activity, Timestamp::max)
}

/// Whether a `running` agent has repeated one identical named tool call enough
/// times to warrant attention. A loop completes tools and refreshes the
/// activity heartbeat, so it cannot trip [`is_stalled`]; the repeat run is the
/// explicit progress-failure certificate. The next differing tool or other
/// progress event clears the run, so the escalation self-heals without human
/// action.
fn is_tool_looping(status: AgentStatus, repeat: Option<&ToolRepeat>, attention_after: u32) -> bool {
    status == AgentStatus::Running && repeat.is_some_and(|repeat| repeat.count >= attention_after)
}

/// Whether a `running` agent's latest turn died on a provider API error with no
/// `Stop` hook to record it — the transcript-tail marker
/// ([`AgentTurnError`], folded in via the context
/// sidecar) postdates the agent's `last_activity`. The faster, more-specific
/// sibling of `is_stalled`: the death certificate is explicit, so the sidebar
/// escalates within a statusline push instead of waiting out the stall window.
/// Only `Running` can be turn-dead — a hook-reported turn end already resolved
/// every other status. Self-clearing: any newer hook event (a prompt, a resume,
/// a rewind) advances `last_activity` past the stale marker. The two clocks
/// (transcript wall-clock vs heartbeat) skew fail-safe — a suppressed real
/// death still hits the stall window, and a stale error can never escalate a
/// row whose activity moved past it. Like `is_stalled`, a RimZ-derived
/// projection over enrichment, never a status the agent reports.
pub fn is_turn_dead(
    status: AgentStatus,
    context: Option<&AgentContext>,
    last_activity: Timestamp,
) -> bool {
    active_turn_error(status, context, last_activity).is_some()
}

/// The turn-error marker that explains a row's displayed state, or `None`. A
/// `running` row reads its *active* marker (one that postdates `last_activity`,
/// the [`is_turn_dead`] death certificate); a `failed` row reads its *terminal*
/// marker (one inside the current turn, so an old error never explains a fresh
/// failure). Every other status has resolved its turn already, so it carries no
/// marker. Shared by the displayed-status projection and the rate-limit-park
/// resume planner so the two never disagree about which error a row is parked
/// on.
fn display_turn_error(
    status: AgentStatus,
    context: Option<&AgentContext>,
    last_activity: Timestamp,
    turn_started_at: Option<Timestamp>,
) -> Option<&AgentTurnError> {
    active_turn_error(status, context, last_activity)
        .or_else(|| terminal_turn_error(status, context, turn_started_at))
}

/// A `running` row's active turn-error marker: it postdates `last_activity`, so
/// the explicit death certificate beats the stall window.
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

/// A `failed` row's terminal turn-error marker: it must fall inside the row's
/// current turn (`turn_started_at` or later), so a stale marker from a prior
/// turn never explains a fresh failure.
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

/// How a turn came to rest when the lifecycle state machine never saw its end,
/// or `None` when no marker applies. Reads `AgentContext::resting_marker`
/// (`NativeWait` at `wait_observed_at` when `settle` is absent or earlier than
/// it, otherwise the stored `settle`): the marker must postdate the agent's
/// `last_activity`, and the row's status must admit the outcome: only a
/// `running` row can complete, propose a plan, or open a native wait, while an
/// interruption also settles a `waiting` row whose native ask Esc cancelled. A
/// turn-ending error releases waiting asks separately through
/// [`AgentTurnError::ended_turn`], not a settle outcome.
///
/// Self-clearing: any newer hook event advances `last_activity` past the marker
/// and drops the row back to its lifecycle status. A RimZ-derived projection
/// over enrichment, never a status the agent reports.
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

/// How a waiting subagent's start instant behaves across refreshes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "at", rename_all = "snake_case")]
pub enum DelegatedWaitStart {
    /// A stable wait-start instant (`permission_review_until`, `open_ask.since`,
    /// or `waiting_since`). A later instant for the same child marks a new wait.
    Fixed(Timestamp),
    /// A provider wait instant that advances on refresh while one prompt stands
    /// (for example Antigravity `NativeWait` `settle.at`). Reopens on entry and
    /// does not reopen on refresh for the same child's wait.
    Refreshed(Timestamp),
    /// No wait-start instant could be read from the child.
    #[default]
    Unknown,
}

/// The waiting subagent that turned a parent card's displayed status to
/// `waiting` through the precedence ladder. Written by `project_display` and
/// nowhere else; every reader that distinguishes a subagent's wait from the
/// parent's own reads this mark.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegatedWait {
    /// The waiting child's session id (`AgentState::agent_id`).
    pub child_id: String,
    /// The waiting child's provider kind.
    pub kind: AgentKind,
    /// Display handle for the child: its petname when launched, else its type/name.
    pub handle: String,
    /// The child's live pane when it is a pane-backed launched child; `None`
    /// for a provider-native or paneless child (answered in the parent's pane).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane: Option<crate::ids::PaneId>,
    /// The child's wait-start reading, used only to open/reopen the parent's
    /// unread episode and trigger a notification.
    #[serde(default)]
    pub start: DelegatedWaitStart,
    /// One-line summary of the child's own open ask when present, else the no-request
    /// sentence its line shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The parent's own projected status was `running` before the wait turned
    /// it to `waiting`; `project_display` stamps it on the card's mark.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own_turn_running: bool,
}

impl DelegatedWait {
    /// One-line description for the card, CLI `description`, `needs_you.reason`,
    /// and `agents show`'s `waiting:` summary.
    pub fn label(&self) -> String {
        match self.detail.as_deref() {
            Some(detail) => format!("@{}: {detail}", self.handle),
            None => format!("@{}: waiting for input", self.handle),
        }
    }

    /// Notification body naming the waiting subagent.
    pub fn notification_body(&self) -> String {
        match self.detail.as_deref() {
            Some(detail) => format!("@{}: {detail}", self.handle),
            None => format!("@{} is waiting for input.", self.handle),
        }
    }

    /// The child's wait-start timestamp when readable (`Fixed` or `Refreshed`).
    pub const fn start_at(&self) -> Option<Timestamp> {
        match self.start {
            DelegatedWaitStart::Fixed(at) | DelegatedWaitStart::Refreshed(at) => Some(at),
            DelegatedWaitStart::Unknown => None,
        }
    }

    /// The stable wait-start timestamp when refreshes do not move it (`Fixed`).
    pub const fn stable_since(&self) -> Option<Timestamp> {
        match self.start {
            DelegatedWaitStart::Fixed(at) => Some(at),
            DelegatedWaitStart::Refreshed(_) | DelegatedWaitStart::Unknown => None,
        }
    }
}

/// Facts only a sidebar row carries into the rung walk: its tool-repeat run,
/// its subagents, the card's own agent, and the room's attention windows.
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

/// Where the displayed-status rung walk stopped.
enum Rung<'a> {
    /// A native wait that still holds: no rung decides.
    Held,
    /// A fresh native-wait or plan marker raises `waiting`.
    NativeWait,
    /// A rung decided the status, with the turn-error label that rung writes.
    Decided(AgentStatus, RungLabel<'a>),
    /// No rung decided; the walked status is the open one.
    Open,
}

/// The card label a deciding rung writes. Borrowed so the agent path, which
/// writes no label, allocates nothing.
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

/// The one displayed-status rung order, shared by the agent's own
/// `rested_status` (no `row`) and the sidebar row's `project_display`. It
/// reads `status`, `phase`, `context`, and `last_activity` from its caller,
/// which on the row path are the card's seeded fields and the child-folded
/// clock, the budget park from `source`, and waiting resolution and turn start
/// from `source` or, with no source, the row's `card_agent`. It leaves `status`
/// normalized past waiting resolution, and `phase` at `Reasoning` for a released
/// wait.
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
        // A limit marker on a refused model the agent has since left rests as if
        // it were gone: the open turn it paused and the errored end it raised alike.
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
        // Only the row path demotes a spent park to failed.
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
        // A turn that finished without a `Stop` hook (Codex `/review` review
        // mode) settles to success instead of spinning until the stall
        // window misreads it as failed.
        Some(TurnSettleOutcome::Complete) => return keep(Success),
        // A turn interrupted without a `Stop` hook is at rest with no result,
        // so settle to idle before the stall window can misread it as failed.
        Some(TurnSettleOutcome::Interrupted) => return keep(Idle),
        Some(TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed) | None => {}
    }
    // A clean end parked on background work: the turn's verdict was earned;
    // the chore hums on under the ⋯ bg marker.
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

/// The refusal step of a card's projection, in place: a card `agent` rests on at
/// `status` that the provider [refuses](super::ParkDemotion::refused) reads
/// failed, with the refusal's sentence when it has one.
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

/// Project one sidebar card's displayed status through the rung order, in
/// place. Each `&mut` slot is the card's own field: its seeded value is the
/// input and the projection is written back there, and a slot no rung or
/// overlay touches keeps its seed. A wait that still holds writes nothing,
/// and a fresh native-wait or plan marker writes `waiting` before any label
/// or overlay. `last_activity` is the row clock after the same-pane and
/// child folds; the budget park and the alert come from `source`, and the
/// fallback when no rung decides is the source's own `rested_status` on its
/// own clock, so a parent kept fresh by a finished child does not stall on
/// its own silence, or the walked status when there is no source. The stall
/// rung runs before the display-only lift of wait and shell work.
/// `card_agent` is the root source or a promoted launched child's own state:
/// waiting resolution (when `source` is absent), a promoted child's turn
/// start, the no-request rung, the stall rung's quiet clock and spent login,
/// the model refusal, and a promoted child's raised ask read it, and the
/// refusal decides before a waiting subagent can turn the card to `waiting`.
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
        // Phase is a head on Running, plus the settled Success/Sleeping/Parked shape
        // that keeps pending background work visible. Other projections to
        // a resting or attention status drop it.
        *phase = TurnPhase::Idle;
    }
}

/// How long after its last compaction-start signal an agent still reads as
/// "compacting". The session's next lifecycle signal clears
/// [`AgentState::compacting_since`], but a crash mid-compact with no next
/// signal would otherwise leave the head pulsing forever, so the projection
/// also expires it past this window. Generous: a large context can take a while
/// to condense.
pub const COMPACTING_WINDOW_SECS: i64 = 90;

const PERMISSION_REVIEW_WINDOW_SECS: u64 = 60;

const PROMPT_LABEL_MAX_CHARS: usize = 160;

/// Borrowed identity for one logical agent card.
///
/// Two cards that both carry a launch id are the same agent exactly when the
/// launch ids are equal, of any kind, or they name the same session. Without a
/// launch on one side, a provisional launch and its registered session share a
/// card when they carry the same stable name within one kind, while exact
/// session ids keep unnamed sessions distinct.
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

/// What smart compaction holds on a card: the compaction epoch and rung its reminder was claimed
/// in, the lowest lifecycle fill observed in the fold since that reminder, and the continue queued
/// behind a compaction command that is still owed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftCompactMark {
    /// The local compaction epoch a reminder rung was claimed in, or `None` when none was claimed
    /// on this session (a mark inherited after compaction, or one a continue set alone). A
    /// registration (`/clear`) drops the whole mark, which re-arms the reminder; an interrupt
    /// clears only `continue_owed` and leaves the epoch spent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compactions: Option<u32>,
    /// The highest reminder rung claimed in `compactions`'s epoch: 1 at the smart-compact line,
    /// 2 at the second line past it. `None` reads as rung 1 (a mark a legacy `WrapUp` stamped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rung: Option<u8>,
    /// Lowest context-window token occupancy observed on a lifecycle event in the fold since the
    /// latest reminder (never from a sidecar; blank or retired readings lower nothing). Reset
    /// when a reminder rung is claimed or a continuation row inherits the mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_water_tokens: Option<u64>,
    /// Lowest explicit `context_pct` observed on a lifecycle event in the fold since the latest
    /// reminder, for guarded kinds (Pi, OMP) that can report a percentage without a
    /// token count. Reset alongside `low_water_tokens`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_water_pct: Option<u8>,
    /// The continue most recently enqueued behind a compaction command, while that record has
    /// not reached a terminal status and the fold has not cleared it: an interrupt, a
    /// registration, a user-authored turn start, any non-keepalive turn start after a compaction
    /// or typed compaction command later than the enqueue (`AgentState::compacted_at` or prior
    /// `AgentState::compacted_awaiting_prompt`), or an automatic compaction that
    /// ends inside the open turn. Another continue's terminal event leaves it. An
    /// interrupt only a provider's turn settle reports (Claude's Esc)
    /// withdraws it at read time, in `AgentState::soft_compact_in_flight`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_owed: Option<OwedContinue>,
}

/// The compaction continue a card is owed: its message, the instant it was enqueued, and
/// whether it survives a stop because its compaction ends the turn now
/// (`MessageRecord::past_stop`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedContinue {
    pub message_id: MessageId,
    pub queued_at: Timestamp,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub past_stop: bool,
}

/// The once-per-turn stall interrupt held on a card: the note that claimed this turn, the instant
/// it was queued, the instant it was typed if it reached the pane, and the instant its message
/// reached a terminal status if the mark survived past settlement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StallInterruptMark {
    pub message_id: MessageId,
    pub queued_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<Timestamp>,
}

/// The session settings accepted by the tuning audit wire.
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

/// One session override and the action that established it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuneOverride<T> {
    pub value: T,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// Runtime seat settings; the budget ledger remains the budget's source of truth.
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

    /// Parse and apply one setting, retaining budget as an audit-only action.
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

/// The `success` or `failed` an `idle` row last rested on, with the [`AgentState::finished_at`]
/// it had there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptVerdict {
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
}

/// One agent session's folded row. The store's lifecycle writers
/// (`append_agent_lifecycle_with_threshold`, `append_adoption`) create rows, and
/// the read side synthesizes rows for panes and sessions RimZ did not launch
/// (`idle_agent_row`, `pane_agent_from_sessionless`, `empty_local_agent`,
/// `ResumeCandidate::from_observation`): a field made mandatory is stamped on
/// every one of these paths.
///
/// A new field bumps `SNAPSHOT_VERSION` (`store/snapshot/view.rs`) and
/// `ROLLUP_CACHE_VERSION` (`store/snapshot/fold.rs`). A change to a field's
/// serialized shape follows the rule on `EventCarryover` in the same `fold.rs`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub molted_from: Option<AgentSessionId>,
    /// Another session of this row's launch holds the agent now: the launch
    /// has a standing row at a higher epoch, or this row never stood beside
    /// one at its own. Derived by the runtime projection from every retained
    /// row, as [`launch_holder`] decides; the fold never sets it. Runtime
    /// scope drops such rows and Audit keeps them with the mark.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaced: bool,
    pub agent_id: AgentSessionId,
    /// Current RimZ launch identity. Unlike `agent_id`, this survives adoption
    /// of the provider's native session id and remains equal to the id exported
    /// to the launched process. Rebinding keeps earlier ids in `prior_launch_ids`.
    /// Every session of one agent shares it across swaps; a lifecycle event's
    /// own launch stamp fences the event and never assigns it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    /// Earlier launch ids, oldest first, without duplicates or the current id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior_launch_ids: Vec<AgentSessionId>,
    /// The RimZ swap of its agent this row belongs to: 0 for a fresh launch,
    /// one more for each restart or molt reservation. Set by the launch event
    /// that reserved it, carried by every later event, raised by a stamped
    /// continuation on a shared session row, and never lowered.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub epoch: u32,
    /// Whether this row folded a `Bound` launch (or a provisional
    /// `agent.attached` bind), kept through failure, pane close, provisional
    /// adoption/absorption, and same-instance launch inheritance. A provisional
    /// row needs it to stand; registered session rows stand without it and use
    /// it to skip duplicate or stale same-launch `Bound` events on resume.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub launch_bound: bool,
    /// The fresh launch's configured system-prompt baseline, unchanged by resume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launch_warnings: Vec<String>,
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether `name` is the launch-stamped user-chosen name. Explicit names
    /// render as the handle after a team role; minted and soft names remain
    /// last-resort instance selectors.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub name_explicit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_ordinal: Option<u32>,
    /// The launch profile selected from `agents/` or `subagents/`, stamped by
    /// the launch event and carried forward like `name`. The agent answers to
    /// `@<profile>` and renders by it; `None` for a bare-kind launch.
    /// `RIMZ_AGENT_PROFILE` remains the pane's sender-attribution identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Profile lookup doorway retained when a fork no longer has its source's parentage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_scope: Option<crate::config::effective::ProfileScope>,
    /// The provider account stamped by the launch event and carried forward like `profile`; `None`
    /// is the provider's own `default` home, including legacy rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<LoginName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<Box<super::TierStamp>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Box<super::LaunchRecord>>,
    /// The requested permission mode after the kind's mapping, not the provider's granted mode.
    /// `None` means unknown: a legacy launch, a kind without a default, or raw permission flags.
    #[serde(flatten, with = "crate::agents::definition::durable_opt_mode")]
    pub mode: Option<crate::agents::PermissionMode>,
    /// The launch's `--isolation` override, carried forward like `mode`;
    /// `None` follows the current profile default, then machine policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::config::Isolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_isolation: Option<crate::config::Isolation>,
    /// The team role this agent launched as (`planner`, `coder`),
    /// stamped by the launch event and carried forward like `profile`. The
    /// agent answers to `@<role>` when that role uniquely names it in scope.
    /// `RIMZ_AGENT_ROLE` remains the pane's sender-attribution identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The team this agent launched under, stamped by the
    /// launch event and carried forward like `role`. It identifies the launch
    /// cohort for resume; routing uses the launch-stamped `channel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Loop task whose workflow run launched this agent, carried from its launch record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_task: Option<String>,
    /// The booking chain of the loop task whose fire launched this agent, nearest booker
    /// first, carried from its launch record; empty for an agent no loop fire started.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loop_booked_by: Vec<crate::agents::LaunchedBy>,
    /// The `on` of the booking whose fire launched this agent, carried from its launch record:
    /// the booker gets this agent's report only when it allows one
    /// (`harness::fleet::report_recipient`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_on: Option<crate::config::CheckOn>,
    /// The loop fire this agent was launched under, carried from its launch record; `rimz loop
    /// show` lists the agent while it has not ended, and `rimz loop stop` stops it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_fire: Option<crate::ids::FireId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<super::observation::Automation>,
    /// Inline multi-agent launch cohort, stamped by `RIMZ_LAUNCH_GROUP` and
    /// carried forward like `team`. Team launches use `team` as their cohort
    /// key; inline layouts use this generated id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_group: Option<String>,
    /// Stable order inside the launch cohort: the layout's agent-cell index for
    /// every team cell, a roleless one included, and every inline cell. A row
    /// from an older launch can hold its role-list index, or none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_ordinal: Option<u32>,
    /// The lane's name while `lane` is set and is not trunk's own, else an
    /// older binary's stamp. No reader takes a lane from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// The lane's is-trunk reading while `lane` is set; a lane-less row is not
    /// in trunk.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub root_lane: bool,
    /// The lane the fold first saw for this row, never moved after. While it is
    /// set, `channel` is its name (absent for trunk's own lane) and `root_lane`
    /// its is-trunk reading. A native child's is its parent's, stamped by the
    /// writer on the event that creates the row. A row without one is in no lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<crate::ids::Lane>,
    /// When this session explicitly ended or the store proved its root process
    /// dead. Runtime views hide stamped rows; audit views retain them so an
    /// explicit resume can recover the provider session within retention.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Timestamp>,
    /// Wrapper resume stamp, cleared by the next lifecycle observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_at: Option<Timestamp>,
    pub status: AgentStatus,
    /// When the row first came to rest on a verdict: `success`, `failed`, or a
    /// clean turn end parked on background work ([`TurnPhase::Parked`]), which
    /// reads as success. Kept while the row rests on one; `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Timestamp>,
    /// The verdict a row now at `idle` came to rest on, when no turn has opened since: a
    /// registration over a finished session rests the row at `idle`, and what it finished on
    /// would be lost. Kept while the row rests at `idle`, `None` otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_verdict: Option<KeptVerdict>,
    /// The running turn's shape (reasoning / acting / parked on background
    /// work), written verbatim from the lifecycle machine's output. Always
    /// [`TurnPhase::Idle`] outside `Running` — the machine normalizes it, so
    /// the illegal combinations are unrepresentable here too.
    #[serde(default)]
    pub phase: TurnPhase,
    /// Ended rows retain the pane identity but omit `foreground_cmdline`
    /// and `spawn_command`.
    pub pane: Option<PaneRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_owner: Option<RuntimeOwner>,
    /// The parent launch id, with session-id fallback for launchless parents.
    ///
    /// Provider-native children always name the parent session.
    ///
    /// Nest under a rendered parent; pane-backed orphans get their own rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<AgentSessionId>,
    /// Provider kind of `parent_agent_id`; absent for legacy and same-kind
    /// provider-native subagent records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_kind: Option<AgentKind>,
    /// Launch generation from the human root. Set for peer-chain agents and
    /// `rimz subagents` children; provider-native subagents stay `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_depth: Option<u8>,
    /// The agent that launched this top-level peer; see
    /// [`LaunchedBy`](crate::agents::LaunchedBy). Subagents use
    /// `parent_agent_id` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_by: Option<crate::agents::LaunchedBy>,
    /// Durable reporting choice stamped on a peer launch; absent means the launcher.
    #[serde(default, skip_serializing_if = "crate::agents::ReportTo::is_launcher")]
    pub report_to: crate::agents::ReportTo,
    pub worktree_path: Option<String>,
    /// Original checkout for an empty-dir agent, independent of its process cwd.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    /// Canonical host directories granted file access at launch and carried on every relaunch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_dirs: Vec<String>,
    /// The checkout had no folder-trust decision at launch, so empty-dir placement displaced it.
    /// Set at launch and carried on every relaunch without re-reading provider trust.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untrusted_checkout: bool,
    /// Latest observed branch for this identity.
    pub worktree_branch: Option<String>,
    /// Every branch this identity was observed on, including its launch branch.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub worktree_branches: BTreeSet<String>,
    pub task: Option<String>,
    /// The session's first usable user prompt. Set once and carried for the
    /// whole session so an unnamed card has a stable label across later turns.
    /// Every row keeps a normalized one-line label of at most 160 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    /// The user's latest prompt, carried forward across events (unlike the
    /// activity-bound `task`). Labels an unnamed session on the sidebar until a
    /// real session name exists.
    /// Every row keeps a normalized one-line label of at most 160 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Full-text wake classification, retained independently of the prompt label.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_wake_only: bool,
    /// Launch-seeded card label (`rimz agents --description`), carried forward.
    /// Ranks below the agent's own session naming and above the prompt on the
    /// card's description line: the agent's own naming outranks it without
    /// erasing it, and an explicit description observation replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Agent-reported transcript path for this session, carried forward from
    /// lifecycle events when available. Display/diagnostic metadata; sidecar
    /// readers keep their own freshness gates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// Provider-reported session lineage from the session store head (Codex
    /// today), carried forward so the rollup projection can collapse the
    /// superseded same-pane `/clear` conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::agents::SessionOrigin>,
    /// Opaque provider account fingerprint observed when this session
    /// registered. It is identity-lifetime state, never a credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    /// The predecessor root condensed into this session, carried forward from
    /// provider compact evidence so the predecessor can be superseded exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_from: Option<AgentSessionId>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Canonical launch-carried budget (`$5.00` or `$20.00/day`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<String>,
    #[serde(default, skip_serializing_if = "AgentTune::is_empty")]
    pub tune: AgentTune,
    /// Durable token and context enrichment. Flattening preserves the persisted
    /// state wire and sidebar JSON keys.
    #[serde(default, flatten)]
    pub usage: AgentUsageSummary,
    /// Rich session-scoped enrichment from a high-frequency out-of-band source
    /// (Claude's statusline). Folded in at snapshot time by
    /// `SidebarSnapshot::with_agent_context`, never reduced from the event log.
    /// Same enrich-only discipline as `context_pct`, though not display-only: its
    /// waiting, settle and error readings feed `effective_status` and
    /// `is_awaiting_input`, and its recorded request is the one
    /// [`Self::last_request_at`] prefers for the cache clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<AgentContext>,
    /// Enrich-only sign-in classification from live context or the accounts cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<SignIn>,
    /// Runtime-ledger projection. The producer and consumers rebuild it from
    /// the budget cache; the event reducer never treats it as durable truth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_park: Option<BudgetPark>,
    /// Loop-catalog projection rebuilt at enrichment, never reduced from events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_waits: Vec<PendingWait>,
    /// Open messages due for this card, projected from the queue at enrichment.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub due_messages: usize,
    /// The pending `stop --when-idle` request, attached at enrichment from its
    /// durable record and never reduced from events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_stop: Option<PendingIdleStop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_ask: Option<RaisedAsk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert: Option<CardAlert>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hibernation: Option<Hibernation>,
    /// Projected from `records/hibernation.json` (`Stage::Unloading`) or an active
    /// `UnloadWakePending` marker so delivery holds every urgency across the unload
    /// and wake transitions without re-reading disk at every check site.
    #[serde(skip)]
    pub unload_transition: bool,
    /// Background shells this session is running, folded from adapter hook
    /// reports and carried forward; cleared when the session ends or
    /// re-registers. Independent of the `Parked` phase.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_shells: Vec<BackgroundShell>,
    /// Code-mode scripts this session is running, folded from adapter hook
    /// reports and carried forward; cleared when the session ends or
    /// re-registers. The card shows one only past
    /// [`crate::agents::BACKGROUND_SCRIPT_SHOWN_AFTER`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background_scripts: Vec<BackgroundScript>,
    /// What the parent asked this *subagent* to do, harvested from the RimZ
    /// Claude mod's agent list. Folded in at snapshot time by
    /// `SidebarSnapshot::with_subagent_context`, never reduced from the event
    /// log; always `None` for a root agent. The expanded card prefers it over the
    /// activity-bound `task` on a child's first row. Same enrich-only discipline
    /// as `context`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_description: Option<String>,
    /// Exact display-only cost for this subagent, folded from its runtime
    /// context sidecar. Never reduced from the event log or added to parent
    /// spend; `None` for root agents and children without an exact source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_cost_usd: Option<f64>,
    /// When this *subagent* began (its `startTime` from the mod report), folded
    /// in alongside `subagent_description`. The card derives elapsed work from it;
    /// `None` for a root agent or before the first report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_started_at: Option<Timestamp>,
    /// When the current provider turn began, stamped from `opened_turn` or a context reset that
    /// rests a session after a turn opened (manual `/compact` or `/clear`). Used for budgets,
    /// delivery, and status; child retention uses `user_turn_started_at`.
    ///
    /// A prompted launch stamps it at launch, and registration restamps an existing start clock. A
    /// promptless launch's first registration leaves it `None` until a turn opens. Stop, automatic
    /// mid-turn compaction, and a prompt waking a parked running row carry the stamp forward.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started_at: Option<Timestamp>,
    /// When the last provider request completed: a turn end, interruption, or successful
    /// compaction close. Carried across registration so resume does not move the idle-compaction
    /// clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_ended_at: Option<Timestamp>,
    /// Best-effort last root tool timestamp, folded from the activity heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_at: Option<Timestamp>,
    /// The user-task boundary used to retire older finished children. Follows `turn_started_at`
    /// except that agent and harness prompt headers carry it forward; context resets advance both
    /// stamps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_turn_started_at: Option<Timestamp>,
    /// Latest non-keepalive submitted prompt, including steers and prompts
    /// resuming parked work. Registration and state observations carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt_at: Option<Timestamp>,
    /// The agent's last request before the open run of keepalive-only turns, the clock
    /// `harness.cache_keepalive_max` caps. `None` when the latest opened turn was not a keepalive
    /// ping; a context reset clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keepalive_since: Option<Timestamp>,
    /// A ping-only turn is open: a prompt whose every section is a cache-keepalive ping opened it
    /// from rest. Its close clears it; any other signal clears it and folds as the work the ping
    /// became.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ping_turn: bool,
    /// When the last ping-only turn closed: the key pacing names the ping by (`request_key`). It
    /// trails the ping's request by up to tens of seconds, so the cache clock counts from the
    /// ping's open instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinged_at: Option<Timestamp>,
    /// When the last ping-only turn opened: the ping's prompt, the input its request follows. A
    /// recorded request older than it predates the ping. While it is no later than `pinged_at`
    /// (its ping has closed), the estimate `last_request_at` returns counts from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping_opened_at: Option<Timestamp>,
    /// The turn stamps the row held when its current turn opened, kept across a run of errored
    /// or unclosed turns. The cache clock reads them in place of the current turn's while a
    /// usage-limit refusal closed that turn, and counts their start among the inputs that stale
    /// the provider's record ([`Self::last_request_at`]); a context reset clears them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_turn: Option<PriorTurn>,
    /// Timestamp of the native prompt that put this session in `Waiting`.
    /// Activity after this instant proves a keyless prompt was answered in the
    /// agent's own UI, so read paths project the row back to work even before
    /// the next lifecycle boundary arrives. Keyed prompts use their durable
    /// completion edge instead because parallel sibling tools also touch the
    /// activity heartbeat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<Timestamp>,
    /// The prompt associated with `waiting_since`. Old lifecycle records have
    /// no identity and therefore replay with this field absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_ask: Option<OpenAsk>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued_asks: Vec<QueuedAsk>,
    /// Provider turn id of the session's most recent turn start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_turn_id: Option<String>,
    /// Provider turn id the most recent start replaced. A turn report carrying
    /// it is a late report from that earlier turn and is dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_turn_id: Option<String>,
    /// Provider id of the most recently ended or interrupted turn. An id-less
    /// close clears it; a parked end preserves it. Matching tools are trailing
    /// output. Registration, a real turn start, or any opened turn clears it;
    /// keepalive pings preserve it.
    #[serde(
        default,
        alias = "interrupted_turn_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub closed_turn_id: Option<String>,
    /// When this agent last began compacting its context window — the timestamp
    /// of its most-recent compaction-start signal (`PreCompact` or Pi
    /// `session_before_compact`). Set by the rollup, cleared by the session's
    /// next lifecycle signal; the sidebar renders a transient "compacting" head
    /// while it is recent (see [`COMPACTING_WINDOW_SECS`]); the delivery gate
    /// also treats a recent marker as busy. Pane-write reconciliation and
    /// wake-in-flight reads use the marker without that expiry because a
    /// composer queues input during the bracket and submits it when compaction
    /// ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacting_since: Option<Timestamp>,
    /// How many times this session has condensed its context window — the count
    /// of completed compactions (`compaction_retires_usage`), carried forward
    /// unchanged on every other event and rendered by the card as `↻ N` from
    /// the first completed compaction. Also re-arms the smart-compaction
    /// reminder.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub compaction_count: u32,
    /// When this session last completed a compaction (`compaction_retires_usage`),
    /// or was opened as a compaction continuation row. Carried forward on every
    /// other event. A compaction command queued before it is withdrawn untyped
    /// (`MessageRecord::broken_row_premise`), and a turn start after it settles
    /// the continue owed from before it (`SoftCompactMark::continue_owed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_at: Option<Timestamp>,
    /// Serialized as `soft_compact_mark`: the unversioned carryover keeps rows an older
    /// binary must decode, and its `soft_compact` key held a mark of another shape, which this
    /// binary reads as absent.
    #[serde(
        default,
        rename = "soft_compact_mark",
        skip_serializing_if = "Option::is_none"
    )]
    pub soft_compact: Option<SoftCompactMark>,
    /// The once-per-turn stall interrupt note claimed for this session's current silence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_interrupt: Option<StallInterruptMark>,
    /// Named tool calls observed for this session.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_calls: BTreeMap<String, u32>,
    /// Open run of consecutive identical tool calls from the activity sidecar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_repeat: Option<ToolRepeat>,
    /// Occupied-context-token reading for the latest smart-compact command this
    /// agent received. The send path suppresses duplicate `/compact` sends while
    /// the carried-forward gauge still equals this baseline, without rescanning
    /// old message events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compact_command_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_reading_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_compaction_evidence: Option<super::context::reading::RetiredReading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_reading: Option<super::context::reading::RetiredReading>,
    /// A compaction retired the carried usage and only compaction ends have
    /// arrived since, so a further end is that compaction reported again and
    /// retires nothing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compaction_retired: bool,
    /// A compaction retired the context and no nonzero lifecycle input split
    /// has been measured since. Sidecar readings resolve the display at the join.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacted_unmeasured: bool,
    /// The next input must not be another compaction. Set by a sent compact
    /// command or a completed `CompactionEnded` that is manual or lands at
    /// rest; cleared only by `TurnStarted`. Registration preserves it; delivery
    /// acknowledgements do not rearm it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_awaiting_prompt: Option<Timestamp>,
    pub last_seen: Timestamp,
    pub last_activity: Timestamp,
    /// When this session first entered the rollup — the timestamp of its
    /// earliest reduced event, set once and carried forward unchanged
    /// (identity, never activity). The sidebar uses it for newest-first group
    /// order and, with `last_prompt_at`, the group's quiet clock. `None` only
    /// on a rollup persisted before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at: Option<Timestamp>,
    /// Ingress time of this conversation's latest on-screen claim. Carried
    /// within the same pane and agent-process incarnation, never inherited
    /// from another conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_screen_at: Option<Timestamp>,
}

/// A row's turn stamps as they stood before a turn opened: what its last request reads as if
/// that turn had never run.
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

/// How [`AgentState::transition`] reads an observation, as the store
/// classifies it once. A snapshot reports current state, so it carries no
/// keepalive reading: snapshot precedes keepalive by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransitionMode {
    /// An ordinary lifecycle edge.
    Edge,
    /// An edge whose prompt is made only of cache-keepalive sections.
    KeepaliveEdge,
    /// A current-state report: no edge, no compaction-bracket close.
    Snapshot,
}

/// Rows of the launch that `id` names: same-kind rows that answer to it, plus
/// rows whose launch key is the launch of the same-kind session it names, of
/// any kind where that key is a `launch_id` and of the same kind where it is
/// the session id of a row holding none (a hand-started root). A row that held
/// a launch before a revive answers to that launch id alone, never to a
/// member's session id. Launch ids are unique across kinds; session ids are
/// kind-scoped. Provider-native children are never members.
/// `address::launch_members` and `harness::fleet::LaunchRows` read this rule.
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

/// The rows of `members` that hold their agent: within each launch, the
/// standing rows at its highest standing epoch. A launch with no standing
/// row (a launch still starting, a lone failed launch) keeps every row.
pub fn launch_holder<'a>(members: &[&'a AgentState]) -> Vec<&'a AgentState> {
    let holders = LaunchHolders::new(members.iter().copied());
    members
        .iter()
        .copied()
        .filter(|agent| !holders.replaced(agent))
        .collect()
}

/// The row `session` is now: its own key while that names a row, else the row that adopted
/// its provisional key when a hook re-keyed it. The adopter is the one unended row of its
/// kind holding `session`'s launch at its epoch; no row, or more than one, answers `None`.
/// A registered key moves nowhere: a successor beside it is a row of its own.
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

/// Whether the agent a launch or session id names has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentEnd {
    /// No retained row answers to the id.
    Unknown,
    /// A holder row is still running or starting.
    Live,
    /// Every holder row is over: ended, or a provisional launch that failed.
    Ended,
}

/// Whether the agent `id` names has ended, read over every retained row. Pass
/// Audit rows: a Runtime projection drops ended and replaced rows, so absence
/// there says nothing about the agent.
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

/// Whether a row of `launch` at `epoch` has stood: the question a swap's
/// bind wait asks of its reservation, before and after the new session
/// adopts the provisional row.
pub fn epoch_stood<'a>(
    agents: impl IntoIterator<Item = &'a AgentState>,
    launch: &AgentSessionId,
    epoch: u32,
) -> bool {
    agents.into_iter().any(|agent| {
        agent.launch_id.as_ref() == Some(launch) && agent.epoch == epoch && agent.stands()
    })
}

/// Highest standing epoch per launch over a set of rows, which answers
/// [`AgentState::replaced`] for each of them in one pass.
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

    /// Whether another session of `agent`'s launch holds the agent.
    pub fn replaced(&self, agent: &AgentState) -> bool {
        self.standing
            .get(agent.launch_key())
            .is_some_and(|&epoch| !(agent.stands() && agent.epoch == epoch))
    }
}

impl AgentState {
    /// Prefer the provider's live fast-mode reading over the launch setting.
    pub fn fast_mode(&self) -> bool {
        self.context
            .as_ref()
            .and_then(|context| context.fast)
            .unwrap_or_else(|| self.record.as_ref().and_then(|record| record.fast) == Some(true))
    }

    /// Record a prompt and own the set-once rule for the first usable prompt.
    pub fn observe_prompt(&mut self, prompt: &str, prompt_wake_only: bool) {
        let label = single_line_prefix(prompt, PROMPT_LABEL_MAX_CHARS);
        if self.first_prompt.is_none() && usable_description(prompt) {
            self.first_prompt = label.clone();
        }
        self.prompt = label;
        self.prompt_wake_only = prompt_wake_only;
    }

    /// Apply the observation-time label rule to legacy persisted rows.
    pub(crate) fn normalize_prompt_labels(&mut self) {
        for prompt in [&mut self.first_prompt, &mut self.prompt] {
            *prompt = prompt
                .as_deref()
                .and_then(|text| single_line_prefix(text, PROMPT_LABEL_MAX_CHARS));
        }
    }

    /// Drop pane-command text once a session has ended.
    pub(crate) fn trim_ended_text(&mut self) {
        if self.ended_at.is_none() {
            return;
        }
        if let Some(pane) = &mut self.pane {
            pane.spawn_command = None;
            pane.foreground_cmdline = None;
        }
    }

    /// Fold one runtime activity heartbeat onto this row: the tool clock always takes the
    /// heartbeat's reading so it survives turn boundaries, while `last_activity` and `tool_repeat`
    /// advance only when the heartbeat is no older than the row's current `last_activity`.
    pub(crate) fn apply_activity(&mut self, touch: &crate::agent_activity::AgentActivity) {
        self.last_tool_at = touch.tool_at;
        if touch.at >= self.last_activity {
            self.last_activity = touch.at;
            self.tool_repeat = touch.repeat.clone();
        }
    }

    /// The last request the cache counts from, shared by every cache-aligned timer
    /// (keepalive, keep-warm holds, the run cap, idle compaction, the card's clock): the
    /// provider's own record of it while that record is current
    /// ([`Self::last_request_recorded`]), else the hook estimate. The estimate is
    /// [`Self::request_key`] with a closed ping counted from its open, which precedes the
    /// ping's request, rather than its close, which can trail it by tens of seconds; a row
    /// whose open is unknown or belongs to a newer, unclosed ping keeps the close. For one
    /// request the record never precedes the estimate's inputs, so a switch of source moves
    /// the value forward by the gap between hook and request; pacing that asks "same
    /// request?" compares [`Self::request_key`] instead, which no switch moves. A request
    /// refused for a usage limit never ran, so neither source counts it (`limit_refusal`).
    pub fn last_request_at(&self) -> Option<Timestamp> {
        self.recorded_request_at().or_else(|| {
            let closed_ping = match (self.ping_opened_at, self.pinged_at) {
                (Some(open), Some(close)) if open <= close => Some(open),
                (_, close) => close,
            };
            self.real_request().max(closed_ping)
        })
    }

    /// Whether [`Self::last_request_at`] is the provider's record rather than the estimate.
    pub fn last_request_recorded(&self) -> bool {
        self.recorded_request_at().is_some()
    }

    /// The provider's recorded request, when no request input (a prompt, a tool result, a
    /// ping's open, the start of the turn [`Self::prior_turn`] names) landed after it: a newer
    /// input means a newer request the refresh has not read yet, so the record is stale. A
    /// ping's own request postdates its open, so it wins over the ping's later close. While a
    /// usage-limit refusal explains the row ([`Self::limit_refusal`]), the newest input is the
    /// one the provider refused, so only the inputs before it can stale the record.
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

    /// The key that names the last request for pacing: the last real request of a closed
    /// turn, or a later closed ping's close (`pinged_at`), a stamp that names the ping but
    /// trails its request, so no timer counts from it. A re-registration at rest
    /// (`/clear`, a restart), or a compaction close with no open bracket, moves
    /// `turn_started_at` past `turn_ended_at` without closing a request, so this then
    /// returns the turn end: it rises from the last turn's start or tool activity to that
    /// turn's Stop, unless a later ping close dominates. A compaction that closes its bracket
    /// at rest also closes a request, stamping both turn stamps, so this moves to the close.
    /// It moves with hook stamps and with a limit marker landing on a turn the refusal closed,
    /// which moves it back to the key it had before that turn; never with the provider's record,
    /// so a request keeps one key whichever source [`Self::last_request_at`] reads.
    pub fn request_key(&self) -> Option<Timestamp> {
        self.real_request().max(self.pinged_at)
    }

    /// The last real request of a closed turn, clamped to that turn's end, read from
    /// [`Self::request_turn`].
    fn real_request(&self) -> Option<Timestamp> {
        let (started, ended) = self.request_turn();
        ended.and_then(|end| {
            started
                .max(self.last_tool_at)
                .map(|request| request.min(end))
        })
    }

    /// The turn start and end the cache clock reads: the row's own, or [`Self::prior_turn`]'s
    /// while the latest turn closed on a usage-limit refusal ([`Self::limit_refusal`]) without
    /// running a root tool. The read is derived, never stored, so it moves back to the prior
    /// request when the limit marker lands after the turn's end. A tool after `prior`'s end
    /// ran in this turn or in an errored turn the carry passed over; either made requests, so
    /// the turn keeps counting. A turn the refusal left open already clamps to the prior end.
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

    /// Whether the error explaining the row's state ([`display_turn_error`] on its raw status)
    /// is a rate or spend limit ([`TurnErrorClass::is_limit`]) no older than the newest request
    /// input: the provider refused that input before inference, so it made no request. A
    /// refusal that ends no turn leaves such a row raw `running` behind a marker newer than its
    /// last activity; a turn that closes errored (Claude's `StopFailure`) leaves it raw `failed`
    /// behind a marker inside the turn. An overload,
    /// unknown or other error can strike after the request read the cache, so it keeps
    /// counting, and any newer activity (a prompt, a tool, a ping) ends the refusal's reading.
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

    /// What a turn opening on this row carries as [`Self::prior_turn`]: the row's turn
    /// stamps, or the carry it already holds when its latest turn closed errored or never
    /// closed (as a refusal that ends no turn leaves it). The fold never sees an error's
    /// class, so such a turn may yet read as a refusal, and a run of refused prompts keeps
    /// the request before the first. A context reset leaves no carry to keep.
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

    /// The compaction seat: `Team` when the agent launched under a team.
    /// `team` is launch-stamped and carried forward on rebirth, so the seat
    /// survives restarts and resumes.
    pub(super) fn compact_seat(&self) -> crate::config::CompactSeat {
        match self.team {
            Some(_) => crate::config::CompactSeat::Team,
            None => crate::config::CompactSeat::Solo,
        }
    }

    /// Checkout used for lane routing, grouping, and agent-started launch placement:
    /// the lane's home, else the displaced checkout, else the process directory.
    pub fn lane_path(&self) -> Option<&str> {
        self.lane_checkout().or(self.worktree_path.as_deref())
    }

    /// Where the agent is working: the displaced checkout, else the directory it
    /// last registered from. Occupancy, worktree removal protection, and worktree
    /// activity read this; a row that changed directory works outside its lane.
    pub fn working_path(&self) -> Option<&str> {
        self.checkout.as_deref().or(self.worktree_path.as_deref())
    }

    /// The checkout a derived row carries beside its process directory, so the
    /// row's own lane path answers as [`Self::lane_path`] does.
    pub fn lane_checkout(&self) -> Option<&str> {
        self.lane
            .as_ref()
            .map(crate::ids::Lane::path)
            .or(self.checkout.as_deref())
    }

    /// The row's lane name: its stored lane's routing name. A row an older
    /// binary wrote before rows stored their lane has none, so it is in no lane.
    pub fn lane_name(&self) -> Option<crate::ids::LaneName> {
        self.lane.as_ref().map(crate::ids::Lane::routing_name)
    }

    /// The team cohort this seat belongs to: its team in its lane, or the team's
    /// `external` instance when the row has no lane name. `None` off a team.
    pub fn team_instance(&self) -> Option<crate::ids::TeamInstanceId> {
        let team = self.team.as_deref().filter(|team| !team.is_empty())?;
        crate::ids::TeamInstanceId::new(team, self.lane_name()).ok()
    }

    /// Whether the row is in trunk's own lane; a lane-less row is not.
    pub fn in_trunk(&self) -> bool {
        self.lane.as_ref().is_some_and(crate::ids::Lane::is_trunk)
    }

    /// Point `channel` and `root_lane` at the lane, when the row has one:
    /// `channel` is its pin name ([`Lane::pin_name`](crate::ids::Lane::pin_name)).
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
            unload_transition: false,
            idle_stop: None,
            raised_ask: None,
            alert: None,
            background_shells: Vec::new(),
            background_scripts: Vec::new(),
            subagent_description: None,
            subagent_cost_usd: None,
            subagent_started_at: None,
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
            last_compact_command_tokens: None,
            retired_context_tokens: None,
            usage_reading_at: None,
            pending_compaction_evidence: None,
            retired_reading: None,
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

    /// A pane-backed child created through `rimz subagents`.
    pub fn is_launched_child(&self) -> bool {
        self.parent_agent_id.is_some() && self.launch_depth.is_some()
    }

    /// Whether this recorded agent's session can resume: its session can
    /// ([`super::registry::session_resumable`]) and it recorded a worktree to resume in.
    pub fn resumable(&self) -> bool {
        super::registry::session_resumable(self.kind.as_str(), &self.agent_id)
            && self
                .worktree_path
                .as_deref()
                .is_some_and(|path| !path.is_empty())
    }

    /// The instant this agent entered rest for round classification: its finish clock,
    /// else an end recorded mid-prompted-turn (reaper end), else the latest of turn end
    /// and last prompt, else registration.
    pub(crate) fn rest_instant(&self) -> Option<Timestamp> {
        if let Some(finished) = self.finished_at {
            return Some(finished);
        }
        // A row that ended while the turn its last prompt opened was still open and
        // has not registered at rest since (the reaper's end that rests a working
        // row at Idle) rests at `ended_at`. A later registration at rest moves
        // `turn_started_at` past `last_prompt_at`, distinguishing a reopened
        // row's subsequent idle close from a reaped turn.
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

    /// Whether a launched child or peer is at rest for round classification, given its
    /// displayed state (`status`, `phase`, `compacting`, `stalled`) and its resolved
    /// verdict finish clock (`finished_at`, carrying a kept verdict's clock at `Idle`).
    /// A live row that has never started a turn is not at rest.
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

    /// Whether the exec wrapper stamped this row resumed and its provider has reported no
    /// lifecycle since: the stamp stands until the provider's own session start (or any later
    /// hook). Only a kind whose resume reports that start before its first prompt
    /// (`reports_start_on_resume`) counts; any other kind may report nothing until a prompt.
    pub fn resumed_provider_unreported(&self) -> bool {
        self.ended_at.is_none()
            && self.resumed_at.is_some()
            && crate::agents::spec_by_kind(self.kind.as_str())
                .is_some_and(|definition| definition.capabilities.reports_start_on_resume)
    }

    /// Whether this row is projected in or transitioning through the unloaded
    /// hibernation stage (unloading, unloaded, or waking before registration).
    pub(crate) fn is_unloaded(&self) -> bool {
        self.unload_transition
            || self
                .hibernation
                .as_ref()
                .is_some_and(Hibernation::is_unloaded)
    }

    /// A provider-native, paneless child rather than a full agent session.
    pub fn is_provider_subagent(&self) -> bool {
        self.parent_agent_id.is_some() && self.launch_depth.is_none()
    }

    /// A parented session, excluded from standalone resume even when pane-backed.
    /// Launch depth alone records a peer's chain budget, not child identity.
    pub fn is_child_session(&self) -> bool {
        self.parent_agent_id.is_some()
    }

    /// The session's reported model: the context's `model_id` when the provider reported one, else
    /// the lifecycle model. For providers with a statusline, an idle `/model` moves the context;
    /// for an Antigravity session with hooks and no statusline, the context holds the previous
    /// response's model until the next response row lands. The card's model label reads the same
    /// precedence (`model_display::model_label_source`).
    pub fn current_model(&self) -> Option<&str> {
        self.context
            .as_ref()
            .and_then(|context| context.model_id.as_deref())
            .or(self.model.as_deref())
    }

    /// The provider account this session belongs to.
    pub fn login_key(&self) -> LoginKey {
        LoginKey::new(self.kind.clone(), self.login.clone().unwrap_or_default())
    }

    /// The agent this one reports to when its supervised run settles: the
    /// parent of a launched child, or the launcher of a top-level peer.
    /// Settle reports, the fleet, park notices, restarts, transcript hooks,
    /// pending-work detection and launches all read it.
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

    /// Whether this row stood as its launch's agent: a registered session
    /// row, or a provisional row whose wrapper bound its pane.
    pub fn stands(&self) -> bool {
        !self.agent_id.is_provisional() || self.launch_bound
    }

    /// Whether this session row is over: ended, or a provisional launch that
    /// failed, which stamps no end.
    pub fn session_over(&self) -> bool {
        self.ended_at.is_some()
            || (self.agent_id.is_provisional() && self.status == AgentStatus::Failed)
    }

    /// The launch this row belongs to: its launch id, else its session id.
    pub fn launch_key(&self) -> &AgentSessionId {
        self.launch_id.as_ref().unwrap_or(&self.agent_id)
    }

    /// Session identity followed by current and prior launch identities.
    pub(crate) fn identity_ids(&self) -> impl Iterator<Item = &AgentSessionId> {
        std::iter::once(&self.agent_id)
            .chain(self.launch_id.iter())
            .chain(&self.prior_launch_ids)
    }

    /// Match this session, its current launch, or any earlier launch identity.
    /// The match ignores the row's kind, and a session id is kind-scoped, so a
    /// caller gathering one agent's rows uses [`launch_members`].
    pub fn answers_to(&self, id: &AgentSessionId) -> bool {
        self.identity_ids().any(|identity| identity == id)
    }

    /// Rebind the process identity without losing earlier launch addresses.
    pub(crate) fn set_launch_id(&mut self, id: AgentSessionId) {
        if self.launch_id.as_ref() == Some(&id) {
            return;
        }
        self.prior_launch_ids.retain(|prior| prior != &id);
        if let Some(previous) = self.launch_id.replace(id) {
            self.prior_launch_ids.push(previous);
        }
    }

    /// Match [`launcher`](Self::launcher) to a candidate session or launch.
    /// A launch id matches across kinds; a session id only within its kind.
    pub fn launcher_is(&self, candidate: &AgentState) -> bool {
        self.launcher().is_some_and(|(kind, id)| {
            candidate.launch_id.as_ref() == Some(id)
                || (kind == &candidate.kind && candidate.answers_to(id))
        })
    }

    /// Whether this row is a seat of a team cohort. An agent-launched team
    /// reports once, through its leader's team run at Done, so its seats
    /// open no per-turn peer runs and stay out of the launcher's fleet.
    pub fn is_team_seat(&self) -> bool {
        self.team.as_deref().is_some_and(|team| !team.is_empty()) && !self.is_launched_child()
    }

    /// Match the parent link to the candidate's current launch, of any kind,
    /// or to its session or earlier launch within the parent's kind.
    pub fn parent_is(&self, candidate: &AgentState) -> bool {
        self.parent_agent_id.as_ref().is_some_and(|id| {
            candidate.launch_id.as_ref() == Some(id)
                || (candidate.answers_to(id)
                    && self.parent_agent_kind.as_ref().unwrap_or(&self.kind) == &candidate.kind)
        })
    }

    /// Whether this agent is inside the bounded compaction window used by
    /// display and delivery gates. The expiry prevents a lost close signal
    /// from leaving those surfaces blocked forever.
    pub fn is_compacting(&self, now: Timestamp) -> bool {
        self.compacting_since
            .is_some_and(|since| now.duration_since(since).as_secs() < COMPACTING_WINDOW_SECS)
    }

    /// Whether this agent is compacting or has compacted since its last prompt.
    pub fn compaction_unprompted(&self, now: Timestamp) -> bool {
        self.is_compacting(now) || self.compacted_since_prompt()
    }

    /// Whether a compaction is awaiting the next real prompt. The marker
    /// is actionable only when durable turn starts can clear it.
    pub fn compacted_since_prompt(&self) -> bool {
        self.compacted_awaiting_prompt.is_some() && self.has_native_turn_started()
    }

    /// Whether this kind reports durable turn starts through a native hook.
    pub(crate) fn has_native_turn_started(&self) -> bool {
        super::spec_by_kind(self.kind.as_str())
            .is_some_and(|spec| spec.capabilities.native_signals.turn_started)
    }

    /// Minimal test fixture with stable identity fields and empty enrichment.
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

    /// One-line activity label for CLI and sidebar rows: a rich session name
    /// that does not merely prefix the prompt, rich session preview, launch
    /// description, live task, first prompt, then latest prompt.
    fn activity_description(&self) -> Option<&str> {
        select_activity_description(
            self.context.as_ref(),
            self.description.as_deref(),
            self.task.as_deref(),
            self.first_prompt.as_deref(),
            self.prompt.as_deref(),
        )
    }

    /// `Self::activity_description` collapsed to a single presentable line —
    /// the form every row-oriented surface (CLI tables, key/value reports) renders.
    pub fn activity_line(&self) -> Option<String> {
        self.activity_description()
            .and_then(single_line_description)
    }

    /// The lifecycle-machine view of this rollup entry — exactly the `prev` the
    /// reducer (and the ingestion anomaly log) folds the next signal onto.
    /// Lossless: `status` and `phase` are stored verbatim from the machine's
    /// last output, and the compacting head persists as `compacting_since`.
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

    /// Current-state observations share this decision between the rollup and
    /// the event follower, without taking an edge or closing compaction.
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

    /// The lifecycle step both the writer and the fold take. A ping-only turn
    /// (opened from rest by a prompt that is only cache-keepalive pings) is no
    /// work of the agent's: its open and its close are no-ops for the lifecycle,
    /// so every audit row and derived signal sees the agent exactly as it was.
    /// The store classifies the `mode`: a [`TransitionMode::Snapshot`] reports
    /// current state without taking an edge or closing a compaction bracket,
    /// whatever its prompt; a [`TransitionMode::KeepaliveEdge`] carries a
    /// prompt made only of keepalive sections.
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
        // The superseded-turn guard in `step` decides first; inside an open
        // ping every report for a real turn the row knows stays a no-op too.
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

    /// The row rests by its durable lifecycle alone: raw `Idle` or `Success`,
    /// or a clean end parked on background work. A read path may also settle a
    /// `Running` row from a provider marker in the context sidecar, which the
    /// durable fold never sees, so only this rest can take an inert ping.
    pub(crate) fn rests_in_lifecycle(&self) -> bool {
        matches!(self.status, AgentStatus::Idle | AgentStatus::Success)
            || (self.status == AgentStatus::Running && self.phase == TurnPhase::Parked)
    }

    /// Status after cheap, context-only projections that every read path can
    /// share. A qualifying provider turn-error marker reads as `paused` for a
    /// pausing class and `failed` otherwise, even when the lifecycle rollup is
    /// still `running` or `waiting` on an ask from that ended turn, and on a
    /// `failed` row whose own turn carries one. Native-input markers raise
    /// `waiting`, provider completion markers settle falsely-running
    /// rows to `success`, interruption markers settle falsely-running or waiting
    /// rows to `idle`, and a clean turn parked on background work reads as
    /// `success`, which opens message delivery gates. Budget-aware callers may
    /// still upgrade a paused projection to `failed`. Resting rows with an
    /// armed one-shot delivery read as `sleeping`. Permissions under automatic
    /// review read as `running` until their attention deadline, without
    /// releasing the raw pane-input guard.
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

    fn resolved_status_phase(&self, now: Timestamp) -> (AgentStatus, TurnPhase) {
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

    /// Decide what a provider's rest report ([`HookOutput::reports_provider_rest`]) at
    /// `reported_at` records against this hook-folded row. A turn the row still holds open ends
    /// with `TurnInterrupted`, as another provider's interrupt hook ends it; when the row also
    /// lists background shells, the same observation empties the list. A parked turn ends cleanly
    /// with an unparked `TurnEnded` when the report rules out live native subagents too, keeping
    /// any owed compaction continue and emptying listed shells when present. Any other row
    /// (including a parked row whose report carries a live subagent) that still lists shells
    /// clears them with a keyless `AskResolved` carrying an empty
    /// `BackgroundShellReport::Snapshot`: `lifecycle::step` ignores `AskResolved` on every
    /// non-waiting row, leaving status, phase, an owed compaction continue, and any open
    /// supervised run untouched while `assemble_agent_state` still applies the empty snapshot.
    /// Copies `transcript_path` and `worktree_path` from the row. Any other row, or a hook output
    /// that does not report provider rest, returns `None`.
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

    /// Whether a provider's report at `reported_at` that it rests ends a turn the hooks still hold
    /// open on this hook-folded row (agy's Escape): running and not parked on background work, or
    /// waiting, with no activity as new as the report. A rest after a normal turn end, or one a
    /// later hook superseded, must not read as an interrupt, which clears an owed compaction
    /// continue.
    fn rest_interrupts_turn(&self, reported_at: Timestamp) -> bool {
        matches!(self.status, AgentStatus::Running | AgentStatus::Waiting)
            && self.phase != TurnPhase::Parked
            && reported_at > self.last_activity
    }

    /// Whether a provider's report at `reported_at` that it rests clears this hook-folded row's
    /// listed background shells: the row still lists at least one shell and has no activity as new
    /// as the report.
    fn rest_clears_background_shells(&self, reported_at: Timestamp) -> bool {
        !self.background_shells.is_empty() && reported_at > self.last_activity
    }

    /// Whether a provider's report at `reported_at` that no background work remains finishes a
    /// turn this hook-folded row holds parked on background work: running in `TurnPhase::Parked`
    /// with no activity as new as the report.
    fn rest_ends_parked_turn(&self, reported_at: Timestamp) -> bool {
        self.status == AgentStatus::Running
            && self.phase == TurnPhase::Parked
            && reported_at > self.last_activity
    }

    /// Whether a stop at `at` is RimZ's own stop for this live card: a hard compaction whose
    /// continue survives the stop (`OwedContinue::past_stop`), or a stall interrupt from its
    /// queuing until a new turn starts or its note reaches a terminal status. Such a stop
    /// records as a clean turn end rather than a person's interrupt.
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

    /// Whether this live card is still owed the continue queued behind its compaction command:
    /// the fold's mark owes it and no interrupt the provider settled after its queue withdrew it,
    /// unless the continue is owed past that stop (`ends_turn_for_rimz`).
    /// A settle is compared with the queue instant, not `last_activity`, since the compaction's
    /// own hooks move activity past an Esc that came before them.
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

    /// A resting status as displayed: an owed compaction continue, a
    /// background shell or script, or a `Working` wait lifts it to running,
    /// and a `Sleeping` wait to sleeping.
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

    /// The agent's displayed status on its own fields and clock, before the
    /// sleep and rest lifts: the shared rung walk with no row evidence.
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

    /// Whether this root still owns an open provider turn. Same-pane ownership
    /// uses this predicate so hook-reported lifecycle and provider-side rest
    /// certificates cannot disagree about which conversation may yield. With
    /// no attached context it reads raw lifecycle status. Every snapshot used
    /// to resolve an address or compare pane owners must attach rest
    /// certificates first.
    pub fn holds_open_turn(&self) -> bool {
        let settled = settled_outcome(self.status, self.context.as_ref(), self.last_activity);
        match self.status {
            AgentStatus::Running => {
                if matches!(
                    settled,
                    Some(TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed)
                ) {
                    return true;
                }
                self.budget_park.is_none()
                    && self.phase != TurnPhase::Parked
                    && active_turn_error(self.status, self.context.as_ref(), self.last_activity)
                        .is_none()
                    && !matches!(
                        settled,
                        Some(TurnSettleOutcome::Complete | TurnSettleOutcome::Interrupted)
                    )
            }
            AgentStatus::Waiting => {
                settled != Some(TurnSettleOutcome::Interrupted)
                    && !waiting_turn_ended(self.context.as_ref(), self.last_activity)
            }
            AgentStatus::Idle
            | AgentStatus::Success
            | AgentStatus::Failed
            | AgentStatus::Paused
            | AgentStatus::Sleeping => false,
        }
    }

    pub(crate) fn is_asking(&self) -> bool {
        self.status == AgentStatus::Waiting && self.holds_open_turn()
    }

    pub(crate) fn is_focused_pair(&self, other: &Self) -> bool {
        self.kind == other.kind
            && (self.on_screen_at.is_some() || other.on_screen_at.is_some())
            && super::spec_by_kind(self.kind.as_str()).is_some_and(|definition| {
                definition.capabilities.same_pane_session
                    == super::SamePaneSessionPolicy::FollowLatest
            })
    }

    /// Order co-resident roots for pane ownership: focused FollowLatest pairs
    /// prefer asks, then the later on-screen stamp. Otherwise open turns lead,
    /// with adapter policy among open pairs and activity among rested pairs.
    /// Registration and session id break the remaining ties deterministically.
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

    /// The currently actionable blocking native ask, if any: present only while
    /// this row still holds an open turn and awaits input.
    pub fn actionable_blocking_ask(&self) -> Option<&OpenAsk> {
        self.open_ask
            .as_ref()
            .filter(|_| self.holds_open_turn() && self.is_awaiting_input())
    }

    /// Actionable prompts: blocking, queued native questions, then raised attention.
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
                                since: ask.since(),
                            },
                            AskDelivery::Raised,
                        )
                    }),
            )
    }

    /// True when the row must reserve pane input for a native prompt. Durable
    /// `Waiting` uses its ask timestamp; provider-local input and rollout plan
    /// markers cover native dialogs without inventing a durable ask record.
    /// A keyed open ask waits for its durable completion edge because parallel
    /// sibling tools also touch activity. Newer activity self-clears keyless
    /// and derived asks. Matching asking-cell proof releases a keyless
    /// auto-reviewed permission too. A newer provider interruption releases an
    /// ask keyed or not. A turn-ending error closes asks too, but releases
    /// pane input only for a recorded Auto, Auto-approve, or Yolo row, which
    /// shows no approval dialog for a background approval. Other modes,
    /// including unknown mode, keep an ask that still reserved input reserved
    /// until newer activity retires the marker, because a background Code Mode
    /// approval may still be live.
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
        ) || (self.status == AgentStatus::Waiting && self.holds_open_turn() && ask_reserves)
    }

    pub(crate) fn permission_settled(&self) -> bool {
        self.status == AgentStatus::Waiting
            && waiting_permission_settled(self, self.context.as_ref())
    }

    /// The open permission of a recorded Auto or Auto-approve row whose
    /// adapter fires the permission hook before its automatic reviewer runs.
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

    /// When an auto-reviewed permission first needs attention. The raw ask
    /// still reserves pane input throughout review; other asks return `None`.
    /// A completed asking cell closes the ask instead of extending review.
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

    /// Whether a permission is still under automatic review, before its
    /// attention deadline. Pane-input guards keep using the raw ask.
    pub fn is_reviewing_permission(&self, now: Timestamp) -> bool {
        self.permission_review_until()
            .is_some_and(|until| now < until)
    }

    /// Arrival of the open permission ask that its asking cell's completion can
    /// settle: a keyless, auto-reviewed permission.
    pub fn settleable_permission_since(&self) -> Option<Timestamp> {
        self.auto_reviewed_permission()
            .filter(|ask| ask.native_key.is_none())
            .map(|ask| ask.since)
    }

    /// The blocking ask visible to attention readers, excluding automatic review
    /// and closed turns. Pane-input reservation may outlive an ended turn.
    pub fn attention_ask(&self, now: Timestamp) -> Option<&OpenAsk> {
        self.open_ask.as_ref().filter(|_| {
            self.holds_open_turn() && self.is_awaiting_input() && !self.is_reviewing_permission(now)
        })
    }

    /// Provider API error currently explaining this row's displayed state, with the class the
    /// adapter stamped on it; the marker retains the upstream label and timestamp for display
    /// and resume decisions.
    pub fn displayed_turn_error(
        &self,
        now: Timestamp,
    ) -> Option<(TurnErrorClass, &AgentTurnError)> {
        let (status, _) = self.resolved_status_phase(now);
        let error = display_turn_error(
            status,
            self.context.as_ref(),
            self.last_activity,
            self.turn_started_at,
        )?;
        Some((error.class, error))
    }

    /// Displayed status and phase of an agent with no sidebar row of its own
    /// (a launched child nests under its parent's card), as
    /// [`AgentState::rowless_card`] reads them.
    pub fn rowless_status(
        &self,
        demotion: &super::ParkDemotion,
        now: Timestamp,
    ) -> (AgentStatus, TurnPhase) {
        let (status, phase, _) = self.rowless_card(demotion, now);
        (status, phase)
    }

    /// The no-request alert ([`unrequested_turn_alert`]) on this agent's turn read at
    /// `status`: when it raised and the sentence its card shows. A row's rung walk and a
    /// nested launched child's line both read it, so the one rule decides both.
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

    /// Displayed status, phase and turn-error label of an agent with no sidebar
    /// row of its own. A displayed fatal or unknown marker reads `failed`, on a
    /// raw-`failed` row too, and so does a displayed pausing marker the card's
    /// [`super::ParkDemotion`] counts as spent; otherwise this is the rested
    /// status lifted by in-flight waits or shells, or by an owed
    /// compaction continue. A limit marker on a model the live agent has
    /// since left rests as if it were gone (a raw-`running` or raw-`failed` row
    /// reads `idle`) unless a budget park outranks it, and a resting agent the
    /// provider [refuses](super::ParkDemotion::refused) then reads `failed`. The
    /// phase follows `project_display`: a running turn keeps its phase, a
    /// clean end parked on background work keeps [`TurnPhase::Parked`] beside
    /// `running`, `success`, and `sleeping`, and every other result reads
    /// [`TurnPhase::Idle`]. The label belongs to that status: the refusal's
    /// sentence when the agent is refused, none when the left model rested it,
    /// else the displayed marker's.
    pub fn rowless_card(
        &self,
        demotion: &super::ParkDemotion,
        now: Timestamp,
    ) -> (AgentStatus, TurnPhase, Option<String>) {
        let (status, phase, label) = if self.budget_park.is_none() && demotion.left_model(self, now)
        {
            let status = match self.status {
                AgentStatus::Running | AgentStatus::Failed => AgentStatus::Idle,
                status => status,
            };
            (status, TurnPhase::Idle, None)
        } else {
            let (status, phase) = self.rowless_marker_status(demotion, now);
            (status, phase, self.displayed_turn_error_label(now))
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

    fn rowless_marker_status(
        &self,
        demotion: &super::ParkDemotion,
        now: Timestamp,
    ) -> (AgentStatus, TurnPhase) {
        let class = self.displayed_turn_error(now).map(|(class, _)| class);
        match class {
            Some(
                TurnErrorClass::Unknown | TurnErrorClass::Failed | TurnErrorClass::NotEntitled,
            ) => (AgentStatus::Failed, TurnPhase::Idle),
            Some(
                class @ (TurnErrorClass::PausedRateLimit
                | TurnErrorClass::PausedSpendLimit
                | TurnErrorClass::PausedOverloaded),
            ) if demotion.is_spent(self, class) => (AgentStatus::Failed, TurnPhase::Idle),
            Some(
                TurnErrorClass::PausedRateLimit
                | TurnErrorClass::PausedSpendLimit
                | TurnErrorClass::PausedOverloaded,
            )
            | None => {
                let rested = self.rested_status(now);
                let status = self.display_rest_status(rested);
                let (_, resolved_phase) = self.resolved_status_phase(now);
                let phase = if (status == AgentStatus::Running && rested == AgentStatus::Running)
                    || (matches!(
                        status,
                        AgentStatus::Running | AgentStatus::Success | AgentStatus::Sleeping
                    ) && resolved_phase == TurnPhase::Parked)
                {
                    resolved_phase
                } else {
                    TurnPhase::Idle
                };
                (status, phase)
            }
        }
    }

    /// The instant this row's silence clock counts from: the latest of
    /// `last_activity`, an open-turn request recorded by its provider, and its
    /// latest hookless wait release ([`quiet_since`]).
    pub(crate) fn quiet_since(&self) -> Timestamp {
        quiet_since(self, self.last_activity)
    }

    /// Displayed status, phase, label, silence verdict, and rest stamps of a child
    /// nested under a parent card. Both `store::snapshot::view`'s `project_sub_agent`
    /// and [`Self::child_activity_lift`] call this single rule so the nested line and
    /// a delegating parent's silence lift never drift.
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
            // An open raised ask waits on the user as the child's own card shows it.
            if raised_ask_lifts(status, phase, self.raised_ask.as_ref()).is_some() {
                (AgentStatus::Waiting, TurnPhase::Idle, label)
            } else {
                (status, phase, label)
            }
        } else if self.is_launched_child() {
            // Ended launched children keep their recorded rest status and are never
            // lifted to Running or Sleeping by an attached wait.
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

    /// Direct-child activity lift over the rollup, mirroring the sidebar row's
    /// live-child and child-activity folds for a launched agent that may have no
    /// row of its own.
    fn child_activity_lift(
        &self,
        agents: &[AgentState],
        demotion: &super::ParkDemotion,
        now: Timestamp,
        stalled_after_secs: u32,
        no_request_after_secs: u32,
    ) -> ChildActivityLift {
        let mut visiting = vec![(&self.kind, &self.agent_id)];
        self.child_activity_lift_inner(
            agents,
            demotion,
            now,
            stalled_after_secs,
            no_request_after_secs,
            &mut visiting,
        )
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
            lift.freshest_activity = Some(
                lift.freshest_activity
                    .map_or(child.last_activity, |prev| prev.max(child.last_activity)),
            );
        }
        lift
    }

    /// Silence verdict at the stall window for an open child: silent mid-turn, or a prompted
    /// launched child resting before its first turn. Raw `Idle`, no `last_prompt_at`, and no end
    /// clock distinguish the latter from a settled interrupt, a finished request, or a reopened
    /// child that a prompt had reached; the carried prompt excludes promptless launches. Effective
    /// status and displayed errors exclude sleep, pause, and errors. Silence runs from
    /// [`Self::quiet_since`], so an open-turn request record or a hookless wait release restarts
    /// the silence window. A mid-turn launched child also lifts activity from its own unended
    /// children ([`Self::child_activity_lift`]), and a mid-turn child whose login window is spent
    /// reads [`ChildSilence::Paused`] rather than stalled.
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
            let lift = if visiting.is_empty() {
                self.child_activity_lift(
                    agents,
                    demotion,
                    now,
                    stalled_after_secs,
                    no_request_after_secs,
                )
            } else {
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
                lift
            };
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

    /// Displayed provider error label, falling back to the effective class words.
    pub fn displayed_turn_error_label(&self, now: Timestamp) -> Option<String> {
        self.displayed_turn_error(now).map(|(class, error)| {
            error
                .label
                .clone()
                .unwrap_or_else(|| class.words().to_owned())
        })
    }

    pub(crate) fn effective_retired_reading(
        &self,
    ) -> Option<super::context::reading::RetiredReading> {
        self.retired_reading
            .filter(|retired| !retired.is_empty())
            .or_else(|| {
                self.retired_context_tokens
                    .and_then(super::context::reading::RetiredReading::from_occupancy_tokens)
            })
    }

    pub(crate) fn attach_context(&mut self, context: Option<AgentContext>) {
        self.context = context;
        let retired = self.effective_retired_reading();
        let compacted_unmeasured = self.compacted_unmeasured;
        let Some(context) = self.context.as_mut() else {
            return;
        };
        let observed_at = context.observed_at;
        let Some(tokens) = context.tokens.as_mut() else {
            return;
        };
        let decoded = tokens.decode_reading(observed_at);
        let filtered =
            super::context::reading::filter_sidecar_decoded(decoded, retired, compacted_unmeasured);
        match filtered.reading {
            None => {
                tokens.clear_reading();
            }
            Some(filtered_reading) => {
                if Some(filtered_reading) != decoded.reading {
                    let legacy_pct = tokens.used_percentage;
                    let legacy_rem = tokens.remaining_percentage;
                    tokens.write_reading_with_legacy_percentages(
                        filtered_reading,
                        legacy_pct,
                        legacy_rem,
                    );
                } else if decoded.unpaired_call.is_some() && filtered.unpaired_call.is_none() {
                    tokens.current_usage = None;
                }
            }
        }
    }

    pub fn joined_context_reading(&self) -> Option<super::context::reading::JoinedContextReading> {
        super::context::reading::join_context_readings(
            self.context.as_ref(),
            &self.usage,
            self.effective_retired_reading(),
            self.compacted_unmeasured,
        )
    }

    /// Tokens currently occupying the window: the folded statusline breakdown,
    /// else the per-call split (`cache_read + cache_write + fresh_input`) the lifecycle rail
    /// reduces. `None` when nothing has reported occupancy yet.
    pub fn context_used_tokens(&self) -> Option<u64> {
        self.context
            .as_ref()
            .and_then(|context| context.tokens.as_ref())
            .and_then(AgentTokenUsage::used_tokens)
            .or_else(|| self.usage.input_context_tokens())
    }

    /// Tokens occupying the window for a `--smart-compact <tokens>` threshold: the
    /// precise composition when known, else the carried turn total or joined
    /// post-compaction estimate. The gauge's `context_used_tokens` withholds a
    /// bare total so it never legends a partial composition; a threshold instead
    /// scales against the same numerator the percent gauge derives from, so
    /// `--smart-compact 100000` fires for a transcript-derived session that
    /// reports only a running total, matching `--smart-compact 70%`, which
    /// already reads that total through the gauge.
    pub fn occupied_context_tokens(&self) -> Option<u64> {
        self.context_used_tokens()
            .or(self.usage.total_tokens)
            .or_else(|| self.post_compaction_usage()?.total_tokens)
    }

    pub(crate) fn post_compaction_usage(&self) -> Option<AgentUsageSummary> {
        if !self.compacted_unmeasured || self.usage.reading().is_some() {
            return None;
        }
        let estimate = self.context.as_ref()?.post_compaction_estimate_reading()?;
        let mut usage = self.usage.clone();
        usage.context_window = self.resolved_context_window();
        usage.write_reading(estimate);
        Some(usage.merge(None, None))
    }

    /// Provider-native display limits from the current window and model-matched catalog facts.
    pub fn native_compaction(&self) -> Option<super::registry::NativeCompaction> {
        let limits = self.context.as_ref().and_then(|context| {
            context
                .model_context_limits
                .as_ref()
                .filter(|limits| context.model_id.as_deref() == Some(limits.model.as_str()))
        });
        super::registry::native_compaction(
            self.kind.as_str(),
            self.record.as_ref().and_then(|record| record.auto_compact),
            self.resolved_context_window()?,
            self.usage.context_capacity,
            limits,
        )
    }

    /// The window denominator: the folded statusline's `context_window_size`,
    /// else the adapter-resolved `context_window`, else the model definition's
    /// default.
    pub fn resolved_context_window(&self) -> Option<u64> {
        self.context
            .as_ref()
            .and_then(|context| context.tokens.as_ref())
            .and_then(|tokens| tokens.context_window_size)
            .or(self.usage.context_window)
            .or_else(|| {
                crate::agents::spec_by_kind(self.kind.as_str())
                    .and_then(|definition| definition.default_context_window)
            })
    }

    /// The real context-window fill: the live token composition over
    /// the model's window. Prefers the precise used/window fraction, then the
    /// folded statusline's `used_percentage`, then a post-compaction estimate
    /// or the carried `context_pct`, so a session with no rich context still
    /// reads its last gauge. Only the used/window fraction is clamped to
    /// `0..=100`; a fallback passes through as its source reported it. `None`
    /// when no source has reported a fill.
    pub fn context_fill_pct(&self) -> Option<f64> {
        match (self.context_used_tokens(), self.resolved_context_window()) {
            (Some(used), Some(window)) if window > 0 => {
                Some((used as f64 / window as f64 * 100.0).clamp(0.0, 100.0))
            }
            _ => self
                .context
                .as_ref()
                .and_then(|context| context.tokens.as_ref())
                .and_then(|tokens| tokens.used_percentage)
                .or_else(|| self.post_compaction_usage()?.context_pct)
                .or(self.usage.context_pct)
                .map(f64::from),
        }
    }
}

/// Collapse whitespace and drop control characters, returning `None` for blank
/// values. Used at render boundaries.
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

/// [`single_line_description`] cut to at most `max_chars` characters without
/// a trailing space. The scan stops at the first visible character past the
/// cut, so a kilobyte prompt costs its label plus any whitespace and control
/// run before that character, not its whole length.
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

/// Whether a description candidate is a harness-injected control turn rather
/// than human-authored text.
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

/// Displayed verdict of a child nested under a parent card, shared between
/// subagent projection (`project_sub_agent`) and direct-child activity lift
/// (`AgentState::child_activity_lift`).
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

/// Direct-child activity folded over the rollup for one launched agent, matching
/// the sidebar row's live-child and child-activity folds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ChildActivityLift {
    /// A current, unended child is working (running and not silent).
    has_live_child: bool,
    /// A current, unended child is waiting on input.
    has_waiting_child: bool,
    /// Freshest `last_activity` across current, unended children.
    freshest_activity: Option<Timestamp>,
}

/// How an open child has gone silent past `stalled_after_secs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildSilence {
    /// Silent past the stall window with no spent login window explaining it.
    Stalled(u64, ChildStall),
    /// Silent mid-turn on a login whose usage window is spent.
    Paused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChildStall {
    MidTurn,
    NeverStarted,
}

/// A placeholder label for a subagent that reported no type — a short id prefix
/// so it reads as a distinct, traceable child rather than the provider kind.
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
