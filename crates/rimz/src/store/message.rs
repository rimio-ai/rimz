//! Durable message vocabulary, header grammar, FIFO/claim/batch selection, and queue codec.
//!
//! Status transitions remain in `writer/queue.rs`.

use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::state::TransitionMode;
use crate::agents::{AgentCardRef, AgentLifecycleObservation, AgentState, AgentStatus};
use crate::ids::{AgentKind, AgentSessionId, LaneName, MessageId, PaneId, RunId, WorkspaceId};
use crate::transcript::SectionOrigin;

mod codec;
pub(crate) mod sender_notice;

pub(super) use codec::MessageStoreErr;
pub(crate) use codec::cached_messages;
pub(in crate::store) use codec::read_status as retained_status;
pub(in crate::store) use codec::{
    append_history_many, list_history, list_pending, read_queue, write_queue,
};

pub const DEFAULT_DELIVERY_WINDOW: Duration = Duration::from_secs(30);
pub const DELIVERY_WINDOW_ENV: &str = "RIMZ_MESSAGE_DELIVERY_WINDOW_MS";
pub const QUEUED_NOTICE_IDLE_DELAY: Duration = Duration::from_secs(5 * 60);
pub const QUEUED_NOTICE_IDLE_ENV: &str = "RIMZ_MESSAGE_QUEUED_NOTICE_IDLE_MS";
pub const QUEUED_NOTICE_BUSY_DELAY: Duration = Duration::from_secs(20 * 60);
pub const QUEUED_NOTICE_BUSY_ENV: &str = "RIMZ_MESSAGE_QUEUED_NOTICE_BUSY_MS";
pub const DEFAULT_COMMAND_DELIVERY_WINDOW: Duration = Duration::from_secs(180);
pub const COMMAND_DELIVERY_WINDOW_ENV: &str = "RIMZ_MESSAGE_COMMAND_DELIVERY_WINDOW_MS";
pub const DEFAULT_COMMAND_VALIDITY: Duration = Duration::from_secs(600);
pub const COMMAND_VALIDITY_ENV: &str = "RIMZ_MESSAGE_COMMAND_VALIDITY_MS";
/// Cap for pre-send delivery failures after a queued claim.
pub const MAX_DELIVERY_ATTEMPTS: u32 = 5;
pub(super) const CLAIM_TTL: Duration = Duration::from_secs(15);

/// Read one live or retained terminal status without opening or folding a store.
pub fn read_status(
    paths: &crate::StatePaths,
    message_id: &MessageId,
) -> crate::store::Result<Option<MessageStatus>> {
    let _guard = crate::disk::lock::WorkspaceLock::acquire(&paths.workspace_lock)?;
    Ok(codec::read_status(
        &paths.messages_dir,
        &paths.message_history_dir,
        message_id,
    )?)
}

/// The record of `message_id`, live or in any history bucket, read under the workspace lock;
/// `None` when neither holds it.
pub(crate) fn read_record(
    paths: &crate::StatePaths,
    message_id: &MessageId,
) -> crate::store::Result<Option<MessageRecord>> {
    let _guard = crate::disk::lock::WorkspaceLock::acquire(&paths.workspace_lock)?;
    Ok(codec::read_record(
        &paths.messages_dir,
        &paths.message_history_dir,
        message_id,
    )?)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "origin")]
pub enum MessageSender {
    #[default]
    Human,
    Agent {
        kind: AgentKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<AgentSessionId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(
            default,
            deserialize_with = "crate::ids::lenient_lane_name",
            skip_serializing_if = "Option::is_none"
        )]
        channel: Option<LaneName>,
    },
    Harness {
        notice: HarnessNotice,
    },
    /// Legacy per-child completion sender retained for queued records in
    /// existing rooms. New completion digests use [`Self::Harness`].
    Subagent {
        kind: AgentKind,
        name: String,
    },
    System,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessNotice {
    CacheKeepalive,
    Deadline,
    SubagentReport,
    AgentReport,
    Wait,
    Signal,
    Stage,
    /// The leader of an agent-launched reporting team, reported when its board reaches Done or
    /// the cohort ends before Done.
    TeamReport,
    /// A launched child `rimz agents restart` handed to a replacement pane with its run
    /// still open; queued for its parent once per handover.
    SubagentRestarted,
    /// A launched child silent past the stall window; queued for its parent once per run.
    SubagentStalled,
    /// An unfinished team at rest; queued once per stage visit.
    TeamStalled,
    /// A stalled agent RimZ interrupted mid-turn; queued at most once per turn.
    StallInterrupt,
    /// An agent-sent message ended without delivery.
    MessageUndelivered,
    /// An agent-sent message is still queued past its class delay.
    MessageQueued,
    /// The agent that started a workflow run without `--detach`, reported when the run ends.
    WorkflowReport,
    /// Preserve newer notices verbatim through older queue rewrites and history pruning.
    #[serde(untagged)]
    Other(String),
}

impl HarnessNotice {
    fn section_origin(&self, sender: String) -> SectionOrigin {
        match self {
            Self::SubagentReport | Self::AgentReport | Self::TeamReport | Self::WorkflowReport => {
                SectionOrigin::Subagent(sender)
            }
            Self::CacheKeepalive
            | Self::Deadline
            | Self::Wait
            | Self::Signal
            | Self::Stage
            | Self::SubagentRestarted
            | Self::SubagentStalled
            | Self::TeamStalled
            | Self::StallInterrupt
            | Self::MessageUndelivered
            | Self::MessageQueued
            | Self::Other(_) => SectionOrigin::Notice(sender),
        }
    }

    pub(crate) fn is_fleet_digest(&self) -> bool {
        matches!(self, Self::SubagentReport | Self::AgentReport)
    }

    /// Whether the notice reports runs the receiver may join first: a fleet digest or a team
    /// result, withdrawn once every run it links is joined.
    pub fn awaits_join(&self) -> bool {
        self.is_fleet_digest() || matches!(self, Self::TeamReport)
    }

    pub(crate) fn header_type(&self) -> String {
        match self {
            Self::CacheKeepalive => "CACHE_KEEPALIVE".to_owned(),
            Self::SubagentReport => "SUBAGENT_REPORT".to_owned(),
            Self::AgentReport => "AGENT_REPORT".to_owned(),
            Self::TeamReport => "TEAM_REPORT".to_owned(),
            Self::SubagentRestarted => "SUBAGENT_RESTARTED".to_owned(),
            Self::SubagentStalled => "SUBAGENT_STALLED".to_owned(),
            Self::TeamStalled => "TEAM_STALLED".to_owned(),
            Self::StallInterrupt => "STALL_INTERRUPT".to_owned(),
            Self::MessageUndelivered => "MESSAGE_UNDELIVERED".to_owned(),
            Self::MessageQueued => "MESSAGE_QUEUED".to_owned(),
            Self::WorkflowReport => "WORKFLOW_REPORT".to_owned(),
            Self::Deadline => "DEADLINE".to_owned(),
            Self::Wait => "WAIT".to_owned(),
            Self::Signal => "SIGNAL".to_owned(),
            Self::Stage => "STAGE".to_owned(),
            Self::Other(notice) => notice.to_ascii_uppercase(),
        }
    }
}

impl MessageSender {
    /// The origin supplied by this sender, independent of the message body.
    fn section_origin(&self) -> SectionOrigin {
        match self {
            Self::Human => SectionOrigin::Human,
            Self::Agent { .. } => SectionOrigin::Agent(self.render()),
            Self::Subagent { .. } => SectionOrigin::Subagent(self.render()),
            Self::Harness { notice } => notice.section_origin(self.render()),
            Self::System => SectionOrigin::Harness,
        }
    }

    /// Conversation traffic: human sends and attributed agent sends, not harness or system text.
    pub fn is_conversation(&self) -> bool {
        matches!(self, Self::Human | Self::Agent { .. })
    }

    pub fn render(&self) -> String {
        match self {
            Self::Human => "user".to_owned(),
            Self::System => "rimz".to_owned(),
            Self::Harness { .. } => "@rimz".to_owned(),
            Self::Subagent { name, .. } => format!("@{name}"),
            Self::Agent {
                kind,
                name,
                role,
                channel,
                ..
            } => {
                let mut rendered =
                    crate::agents::petname::sender_handle(role.as_deref(), name.as_deref(), kind);
                if let Some(channel) = channel {
                    rendered.push('#');
                    rendered.push_str(channel.as_str());
                }
                rendered
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryGate {
    Done,
    Any,
    Resume,
}

impl DeliveryGate {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Any => "any",
            Self::Resume => "resume",
        }
    }
}

impl std::fmt::Display for DeliveryGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A context-fill threshold that triggers a manual `/compact` in the agent's own
/// composer before the steered or queued text is delivered. An agent compacts on
/// its own only at its ceiling (Codex around 90%), so a prompt sent past that
/// ceiling can be cut in half by a compaction that fires mid-turn. A lower
/// threshold compacts *first*, so the prompt always lands against a fresh window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoCompact {
    /// Compact once the window is at least this full, in percent (0..=100).
    Percent(u8),
    /// Compact once at least this many tokens occupy the window.
    Tokens(u64),
}

impl AutoCompact {
    /// Parse a threshold: `70%` is a percentage of the window, while `120000`
    /// or `180k` is an absolute occupied-token count.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let raw = raw.trim();
        if let Some(pct) = raw.strip_suffix('%') {
            let pct: u8 = pct
                .trim()
                .parse()
                .map_err(|_| format!("invalid auto-compact percentage `{raw}`"))?;
            if pct > 100 {
                return Err(format!("auto-compact percentage `{pct}` exceeds 100"));
            }
            Ok(Self::Percent(pct))
        } else {
            let (mantissa, scale) = match raw.as_bytes().last() {
                Some(b'k' | b'K') => (&raw[..raw.len() - 1], 1_000),
                Some(b'm' | b'M') => (&raw[..raw.len() - 1], 1_000_000),
                _ => (raw, 1),
            };
            let count: u64 = mantissa.trim().parse().map_err(|_| {
                format!(
                    "invalid auto-compact threshold `{raw}`; use `70%`, a token count, or a `k`/`m` count like `180k`"
                )
            })?;
            let tokens = count
                .checked_mul(scale)
                .ok_or_else(|| format!("auto-compact threshold `{raw}` is too large"))?;
            Ok(Self::Tokens(tokens))
        }
    }

    /// Parse a native auto-compaction window: 100k through 1M tokens, never a percentage.
    pub fn parse_native_window(raw: &str) -> Result<u64, String> {
        match Self::parse(raw)? {
            Self::Tokens(tokens) if (100_000..=1_000_000).contains(&tokens) => Ok(tokens),
            _ => Err("auto-compact must be a token count from 100k through 1M".to_owned()),
        }
    }

    /// Whether the occupied tokens reach this threshold. Percentages require a nonzero window.
    pub(crate) fn reached(self, occupied: u64, window: Option<u64>) -> bool {
        match self {
            Self::Percent(percent) => window.is_some_and(|window| {
                window > 0 && u128::from(occupied) * 100 >= u128::from(window) * u128::from(percent)
            }),
            Self::Tokens(tokens) => occupied >= tokens,
        }
    }

    /// Whether `agent`'s current context fill has reached this threshold. An
    /// unknown fill never triggers — a missing reading is not a full window.
    pub fn triggered(self, agent: &AgentState) -> bool {
        let Some(fill) = agent.context_fill() else {
            return false;
        };
        match self {
            Self::Percent(pct) => {
                if let (Some(occupied), Some(window)) = (fill.tokens(), fill.window()) {
                    return self.reached(occupied, Some(window));
                }
                fill.exact_percent()
                    .is_some_and(|exact| exact >= f64::from(pct))
            }
            Self::Tokens(_) => fill
                .tokens()
                .is_some_and(|used| self.reached(used, fill.window())),
        }
    }
}

impl std::fmt::Display for AutoCompact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Percent(pct) => write!(f, "{pct}%"),
            Self::Tokens(tokens) => write!(f, "{tokens} tokens"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageStatus {
    #[serde(alias = "pending")]
    Queued,
    Claimed,
    Sent,
    Delivered,
    TimedOut,
    Errored,
    #[serde(alias = "removed")]
    Canceled,
    Abandoned,
    Expired,
    Archived,
}

impl MessageStatus {
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Delivered
                | Self::TimedOut
                | Self::Errored
                | Self::Canceled
                | Self::Abandoned
                | Self::Expired
                | Self::Archived
        )
    }

    pub const fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Claimed)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Claimed => "claimed",
            Self::Sent => "sent",
            Self::Delivered => "delivered",
            Self::TimedOut => "timed_out",
            Self::Errored => "errored",
            Self::Canceled => "canceled",
            Self::Abandoned => "abandoned",
            Self::Expired => "expired",
            Self::Archived => "archived",
        }
    }
}

impl std::fmt::Display for MessageStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageBody {
    #[default]
    Prompt,
    Command,
}

impl MessageBody {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Command => "command",
        }
    }

    pub fn delivery_window(self) -> Duration {
        match self {
            Self::Prompt => env_ms(DELIVERY_WINDOW_ENV).unwrap_or(DEFAULT_DELIVERY_WINDOW),
            Self::Command => {
                env_ms(COMMAND_DELIVERY_WINDOW_ENV).unwrap_or(DEFAULT_COMMAND_DELIVERY_WINDOW)
            }
        }
    }

    /// Whether an unconfirmed pane write may be repeated. Duplicate prompts are
    /// recoverable; duplicate commands such as `/compact` can destroy context.
    pub const fn resends_unconfirmed(self) -> bool {
        match self {
            Self::Prompt => true,
            Self::Command => false,
        }
    }
}

impl std::fmt::Display for MessageBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfterCondition {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// The watched agent's launch, so the condition follows it through a restart or molt
    /// onto another provider; absent on conditions an older binary wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub met_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhenCondition {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// The watched agent's launch, so the condition follows it through a restart or molt
    /// onto another provider; absent on conditions an older binary wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    pub address: String,
    pub status: AgentStatus,
    pub dwell_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub met_at: Option<Timestamp>,
}

impl AfterCondition {
    pub fn card_ref(&self) -> AgentCardRef<'_> {
        AgentCardRef::new(&self.kind, &self.agent_id, self.agent_name.as_deref())
            .with_launch(self.launch_id.as_ref())
    }

    pub fn expiry_reason(&self) -> String {
        format!(
            "watched agent {} ended before it finished its queued work",
            self.address
        )
    }
}

impl WhenCondition {
    pub fn card_ref(&self) -> AgentCardRef<'_> {
        AgentCardRef::new(&self.kind, &self.agent_id, self.agent_name.as_deref())
            .with_launch(self.launch_id.as_ref())
    }

    pub fn expiry_reason(&self) -> String {
        format!(
            "watched agent {} ended before '{} {}' was met",
            self.address,
            self.status.as_str(),
            format_dwell(self.dwell_secs)
        )
    }
}

/// A condition a queued message is worth delivering under. Every premise on a record must
/// hold; once one breaks, the record is withdrawn `Canceled` with the broken premise as its
/// reason, and its sender is never told. `about_run`, `idle_since`, `soft_compact` and the
/// fleet-digest sender keep the older premises in their own fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "premise")]
pub enum Premise {
    /// Holds until this instant.
    Lifespan { until: Timestamp },
    /// Holds while the receiver's `last_prompt_at` is no later than this copy, taken at the
    /// sender's decision; `None` is earlier than any prompt.
    NotPromptedSince {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_prompt_at: Option<Timestamp>,
    },
    /// Holds while the team board in `checkout` stays on the visit to `stage` that began at
    /// `started_at`. A board that cannot be read holds it.
    StageVisit {
        checkout: std::path::PathBuf,
        stage: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<Timestamp>,
    },
    /// Holds while the receiver's provider-limit park that began at `parked_since` is still
    /// open: its park record names the same episode. A record that cannot be parsed holds it.
    ProviderPark { parked_since: Timestamp },
    /// Holds while the message `message_id` is still waiting to be typed (queued or claimed).
    StillQueued { message_id: MessageId },
    /// Holds while the receiver's occupied context reads at or over `threshold` tokens and
    /// its prompt cache has not gone cold: a stage hand-off's compaction, judged only on a row
    /// at rest (`message::premise::broken`); it holds while the receiver's turn is open. It
    /// leaves the record out of the command-validity window.
    OverHandOffLimit { threshold: u64 },
    /// Holds while the receiver's row holds an open turn whose occupied context reads at or over
    /// `threshold` tokens, until RimZ's own key ends that turn: a RimZ-enforced auto-compact
    /// ceiling's hard compaction, judged in `MessageRecord::broken_row_premise` and retired at
    /// the key (`MessageRecord::retire_premises_at_key`).
    OverCeiling { threshold: u64 },
    /// Holds while the receiver's row holds an open turn, its quiet clock is no later than
    /// `quiet_since`, and its stall mark names this record, until RimZ's own key ends that turn.
    StillStalled { quiet_since: Timestamp },
    /// A premise a newer binary wrote, kept verbatim through queue rewrites; it holds.
    #[serde(untagged)]
    Other(serde_json::Value),
}

impl Premise {
    /// No premise: written out at a sender whose message stays true until it is delivered.
    pub const NONE: Vec<Self> = Vec::new();

    /// Whether this premise stops being judged once RimZ's own key ends the receiver's turn:
    /// past that key the stop is RimZ's, and the record waits for the boundary it made.
    pub(crate) fn ends_at_key(&self) -> bool {
        matches!(self, Self::OverCeiling { .. } | Self::StillStalled { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypingHoldReplay {
    Steer,
    Interrupt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypingHold {
    pub until: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay: Option<TypingHoldReplay>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

impl TypingHold {
    pub(super) fn with_replay(self, replay: Option<TypingHoldReplay>, force: bool) -> Self {
        Self {
            replay: self.replay.max(replay),
            force: self.force || force,
            ..self
        }
    }
}

/// The `"enter": true` key every message record and message audit event writes, which nothing
/// reads. Binaries through 0.4.3, and builds before the key was retired, require it and fail to
/// decode a queue row or a message event without it, and worktrees share one store. Any stored
/// value decodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetiredEnter;

impl Serialize for RetiredEnter {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bool(true)
    }
}

impl<'de> Deserialize<'de> for RetiredEnter {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(deserializer)?;
        Ok(Self)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub message_id: MessageId,
    /// Messages that opened the sender turn which authored this message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub in_reply_to: Vec<MessageId>,
    /// The run this record reports on; delivery cancels it once that run has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about_run: Option<RunId>,
    pub workspace_id: WorkspaceId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// The receiver agent's launch, set at enqueue from the row it resolved to and never
    /// changed after. With it the record follows its agent across a restart or molt, of any
    /// kind; a record without one (an older binary's, or a bare pane's) matches by kind and
    /// session or name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    /// The epoch of the receiver row the last pane write for this record was checked
    /// against, stamped with the write that marks it `Sent`. An uncorrelated delivery ack
    /// from a row at a higher epoch (a session a swap put in place) does not confirm it;
    /// absent on records an older binary wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_epoch: Option<u32>,
    /// Receiver handle as resolved at enqueue, e.g. `@coder#auth`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::ids::lenient_lane_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel: Option<LaneName>,
    #[serde(default)]
    pub sender: MessageSender,
    /// Background orchestration traffic never earns a dollar-budget waiver.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automated: bool,
    /// The sender asked for a message back: the delivered `From:` line ends with
    /// `REPLY_WANTED_MARK`, and nothing else reads it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_wanted: bool,
    #[serde(default)]
    pub body: MessageBody,
    pub text: String,
    #[serde(default)]
    pub enter: RetiredEnter,
    pub gate: DeliveryGate,
    /// Deliver even when Waiting reserves the agent's next input; without it Waiting defers
    /// delivery to a later boundary. Mirrors `message --force`, and `--steer --force` for a kind
    /// without a `message::prompt_chord`.
    #[serde(default)]
    pub force: bool,
    /// The pane this claim writes to: stamped at claim, then kept as history on `Sent` and on an
    /// `Errored` record that a failed write ended. A `Queued` record carries none, so each attempt
    /// writes to the pane its card holds then; delivery ignores one an older record still carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    pub status: MessageStatus,
    pub enqueued_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub register_by: Option<Timestamp>,
    /// Delivery claims made against this record. Claim/pre-send failures use
    /// this as the `MAX_DELIVERY_ATTEMPTS` guard.
    #[serde(default)]
    pub attempts: u32,
    /// Prompt sends that reached a pane but were not confirmed by a lifecycle
    /// hook. Stale-`Sent` prompt reconciliation uses this as the
    /// `DEFAULT_MAX_DELIVERY_ATTEMPTS` guard; commands are never resent.
    #[serde(default)]
    pub unconfirmed_sends: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<Timestamp>,
    /// Last pane write for this record. Unlike pane and batch identity, this
    /// survives an unconfirmed-send requeue so a correlated late
    /// acknowledgement can still settle the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sent_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<Timestamp>,
    /// Earliest delivery time for scheduled messages. The turn-boundary gate
    /// still decides which agent states may receive the message once this floor
    /// has passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<Timestamp>,
    /// Other agents whose queued work must finish before this message can
    /// enter its receiver's FIFO lane.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<AfterCondition>,
    /// Agent status episodes that must reach their configured dwell before
    /// this message can enter its receiver's FIFO lane.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<WhenCondition>,
    /// Wake hint when a ready queued head cannot deliver; it never gates queued
    /// readiness or claim leases. On `Sent`, a reconciliation deferral sets the
    /// shared deadline for reconciliation and read-side holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing_hold: Option<TypingHold>,
    /// A cache keepalive sent close to its cache's expiry: it skips the typing hold and the
    /// queued records ahead of it on its card, and no other gate. It claims alone so no follower
    /// rides past the hold, and once claimed or sent it holds the records it passed. An operator
    /// requeue (`requeue_from`) drops it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forced_keepalive: bool,
    /// The once-only sender notice for this message's long-queued state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_notice_at: Option<Timestamp>,
    /// When a blocking wait of the receiving agent first stopped on this
    /// `Queued` prompt to announce it. Set once, never cleared; a requeued
    /// copy starts without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announced_at: Option<Timestamp>,
    /// When set, deliver a `/compact` ahead of the text if the agent's context
    /// fill has reached this threshold at delivery time, so the message lands
    /// against a fresh window instead of racing the agent's own auto-compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<AutoCompact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_compact: Option<SoftCompactStep>,
    /// For a continue, the compaction command it was queued behind. Delivery withdraws the
    /// continue once that command has ended without reaching the pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows_command: Option<MessageId>,
    /// For a continue, that its compaction ends the agent's turn now rather than at the turn's
    /// end (`rimz agents compact --hard`): the fold marks it owed past a stop
    /// (`OwedContinue::past_stop`); a steer folds it onto the command's line only on a
    /// [`crate::agents::CompactContinuation::InlineNextPrompt`] kind (`steer_batch_indices`). A
    /// requeued copy (`requeue_from`) owes nothing past a stop: its compaction is over.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub past_stop: bool,
    /// For a smart-compact command, the occupied-context-token reading the
    /// trigger fired on. While a carried-forward stale gauge still equals this
    /// baseline, the send path suppresses duplicate `/compact` commands; a new
    /// reading re-enables compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_context_tokens: Option<u64>,
    /// The later of `turn_started_at` and `turn_ended_at` on the idle decision row.
    /// Delivery and standalone-compaction repeat refusal detect a later turn edge.
    /// Tagged cancels retain their reason in `last_error` through
    /// `store::writer::queue::normalize_terminal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_since: Option<Timestamp>,
    /// The premises this message is delivered under, beside the older ones above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub premises: Vec<Premise>,
    /// Set only by a premise withdrawal (`store::writer::queue::withdraw_if`): the record ended
    /// `Canceled` because a premise broke, and `last_error` names it. A user's cancel of the same
    /// record leaves it unset.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
    /// Shared stamp for records sent in one batched paste; the message id of the
    /// first member left after the write check withdraws the broken ones.
    /// Set at send time, cleared when the reconciler requeues an unconfirmed send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<MessageId>,
    /// On a `rimz teams resume` prompt, the members its return brings back: the prompt stands in
    /// for the stage re-wake each of them would take on that return
    /// (`harness::team_stage::with_rewake`), while it is pending and, once delivered, for a resume
    /// that began before the delivery or a registration within a delivery window after it. Empty
    /// on every other record, on one an older binary wrote, and on a `message requeue` copy; an
    /// older binary that rewrites the live queue drops it, and the return then wakes as if it had
    /// no prompt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub team_return: Vec<ReturningMember>,
    /// The text went to the provider on its own command line, never into a pane
    /// (`Store::record_argv_prompt`): left unconfirmed, it times out instead of being typed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_argv: bool,
    /// An interrupt delivery pressed the receiver's interrupt key for this record
    /// (`Store::retire_premises_at_key`). Mirrored into terminal message events so a
    /// `STALL_INTERRUPT` that pressed the key keeps its once-per-turn mark even when its
    /// text was never typed; omitted when false, and cleared on `requeue_from`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub key_pressed: bool,
}

/// A team member a `rimz teams resume` prompt's return brings back: the launch and the epoch it
/// comes back at, which a later swap of that launch moves past.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturningMember {
    pub launch_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub epoch: u32,
}

fn is_zero(epoch: &u32) -> bool {
    *epoch == 0
}

/// A smart-compaction record's role. `WrapUp` is the steer-only reminder to compact that only an
/// older binary sharing the store still queues; `Continue` is the continue queued behind a
/// compaction command. Both spellings stay, since records and events on disk carry them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoftCompactStep {
    WrapUp,
    Continue,
}

impl MessageRecord {
    /// `Errored` stays out: a send failure errors inside the sender's own `rimz message` call,
    /// which reports it.
    pub(crate) fn wants_undelivered_notice(&self) -> bool {
        matches!(self.sender, MessageSender::Agent { .. })
            && matches!(
                self.status,
                MessageStatus::Archived
                    | MessageStatus::TimedOut
                    | MessageStatus::Abandoned
                    | MessageStatus::Expired
            )
    }

    pub(crate) fn wants_queued_notice(&self) -> bool {
        matches!(self.sender, MessageSender::Agent { .. }) && self.status == MessageStatus::Queued
    }

    fn ships_headerless(&self) -> bool {
        match (&self.sender, self.body) {
            (MessageSender::System | MessageSender::Human, _) => true,
            (_, MessageBody::Command) => true,
            (
                MessageSender::Agent { .. }
                | MessageSender::Subagent { .. }
                | MessageSender::Harness { .. },
                MessageBody::Prompt,
            ) => false,
        }
    }

    /// Written to the pane and not yet finalized.
    pub fn in_flight(&self) -> bool {
        self.status == MessageStatus::Sent || self.awaiting_late_ack()
    }

    /// A delivered prompt that is the human's own input. Agent senders carry
    /// identity, system senders cover nudges and deliberately unattributed text,
    /// background orchestration marks records automated, and resume gates stay
    /// excluded for persisted records.
    pub fn is_user_input(&self) -> bool {
        matches!(self.sender, MessageSender::Human)
            && !self.automated
            && self.gate != DeliveryGate::Resume
    }

    /// A record addressed to a live agent card.
    pub fn new(
        workspace_id: WorkspaceId,
        agent: &AgentState,
        text: String,
        gate: DeliveryGate,
    ) -> Self {
        Self::new_for_card(
            workspace_id,
            agent.kind.clone(),
            agent.agent_id.clone(),
            agent.name.clone(),
            text,
            gate,
        )
        .with_launch_id(agent.launch_id.clone())
    }

    pub fn new_for_card(
        workspace_id: WorkspaceId,
        kind: AgentKind,
        agent_id: AgentSessionId,
        agent_name: Option<String>,
        text: String,
        gate: DeliveryGate,
    ) -> Self {
        let now = Timestamp::now();
        Self {
            message_id: MessageId::new(),
            in_reply_to: Vec::new(),
            about_run: None,
            workspace_id,
            kind,
            agent_id,
            agent_name,
            launch_id: None,
            sent_epoch: None,
            address: None,
            channel: None,
            sender: MessageSender::Human,
            automated: false,
            reply_wanted: false,
            body: MessageBody::Prompt,
            text,
            enter: RetiredEnter,
            gate,
            force: false,
            pane_id: None,
            status: MessageStatus::Queued,
            enqueued_at: now,
            updated_at: now,
            register_by: None,
            attempts: 0,
            unconfirmed_sends: 0,
            last_attempt_at: None,
            last_sent_at: None,
            last_error: None,
            delivered_at: None,
            not_before: None,
            after: Vec::new(),
            when: Vec::new(),
            retry_after: None,
            typing_hold: None,
            forced_keepalive: false,
            queued_notice_at: None,
            announced_at: None,
            auto_compact: None,
            soft_compact: None,
            follows_command: None,
            past_stop: false,
            compacted_context_tokens: None,
            idle_since: None,
            premises: Vec::new(),
            withdrawn: false,
            batch_id: None,
            team_return: Vec::new(),
            on_argv: false,
            key_pressed: false,
        }
    }

    /// Fresh `Queued` copy of a terminal record for `message requeue`.
    pub fn requeue_from(record: &MessageRecord) -> MessageRecord {
        let mut message = Self::new_for_card(
            record.workspace_id.clone(),
            record.kind.clone(),
            record.agent_id.clone(),
            record.agent_name.clone(),
            record.text.clone(),
            record.gate,
        )
        .with_launch_id(record.launch_id.clone())
        .with_address(record.address.clone())
        .with_channel(record.channel.clone())
        .with_sender(record.sender.clone())
        .with_automated(record.automated)
        .with_in_reply_to(record.in_reply_to.clone())
        .with_about_run(record.about_run.clone())
        .with_premises(record.premises.clone())
        .with_force(record.force)
        .with_auto_compact(record.auto_compact)
        .with_body(record.body)
        .with_not_before(record.not_before)
        .with_after(
            record
                .after
                .iter()
                .cloned()
                .map(|mut condition| {
                    condition.met_at = None;
                    condition
                })
                .collect(),
        )
        .with_when(
            record
                .when
                .iter()
                .cloned()
                .map(|mut condition| {
                    condition.met_at = None;
                    condition
                })
                .collect(),
        );
        message.soft_compact = record.soft_compact;
        message.follows_command = record.follows_command.clone();
        message.reply_wanted = record.reply_wanted;
        message
    }

    #[must_use]
    pub fn with_launch_id(mut self, launch_id: Option<AgentSessionId>) -> Self {
        self.launch_id = launch_id;
        self
    }

    #[must_use]
    pub fn with_address(mut self, address: Option<String>) -> Self {
        self.address = address;
        self
    }

    #[must_use]
    pub fn with_automated(mut self, automated: bool) -> Self {
        self.automated = automated;
        self
    }

    /// Attach the messages that opened the authoring turn.
    #[must_use]
    pub fn with_in_reply_to(mut self, in_reply_to: Vec<MessageId>) -> Self {
        self.in_reply_to = in_reply_to;
        self
    }

    #[must_use]
    pub fn with_about_run(mut self, about_run: Option<RunId>) -> Self {
        self.about_run = about_run;
        self
    }

    #[must_use]
    pub fn with_premises(mut self, premises: Vec<Premise>) -> Self {
        self.premises = premises;
        self
    }

    /// Attach a context-fill threshold that delivers a `/compact` ahead of the
    /// text when the window is full enough at delivery time.
    #[must_use]
    pub fn with_auto_compact(mut self, auto_compact: Option<AutoCompact>) -> Self {
        self.auto_compact = auto_compact;
        self
    }

    #[must_use]
    pub fn with_body(mut self, body: MessageBody) -> Self {
        self.body = body;
        self
    }

    /// Deliver past Waiting at the boundary, mirroring `message --force`.
    #[must_use]
    pub fn with_force(mut self, force: bool) -> Self {
        self.force = force;
        self
    }

    #[must_use]
    pub fn with_pane_id(mut self, pane_id: PaneId) -> Self {
        self.pane_id = Some(pane_id);
        self
    }

    #[must_use]
    pub fn with_not_before(mut self, not_before: Option<Timestamp>) -> Self {
        self.not_before = not_before;
        self
    }

    #[must_use]
    pub fn with_after(mut self, after: Vec<AfterCondition>) -> Self {
        self.after = after;
        self
    }

    #[must_use]
    pub fn with_when(mut self, when: Vec<WhenCondition>) -> Self {
        self.when = when;
        self
    }

    #[must_use]
    pub fn with_channel(mut self, channel: Option<LaneName>) -> Self {
        self.channel = channel;
        self
    }

    /// Record who queued the message without duplicating the message body.
    #[must_use]
    pub fn with_sender(mut self, sender: MessageSender) -> Self {
        self.sender = sender;
        self
    }

    /// Whether this record belongs to the logical agent card `(kind, agent_id)`:
    /// the exact session id, or the stable `agent_name` when one is carried. A
    /// message queued against a provisional `launch_*` card keeps the launch id,
    /// so name matching is what folds it into the session that card becomes on
    /// registration — one card, one FIFO queue.
    pub fn card_ref(&self) -> AgentCardRef<'_> {
        AgentCardRef::new(&self.kind, &self.agent_id, self.agent_name.as_deref())
            .with_launch(self.launch_id.as_ref())
    }

    pub fn same_card(&self, card: AgentCardRef<'_>) -> bool {
        self.card_ref().matches(card)
    }

    pub fn same_agent_card(&self, agent: &AgentState) -> bool {
        self.same_card(agent.card_ref())
    }

    /// Whether a blocking wait run by `card` stops on this record at `now`: a
    /// person's or an agent's prompt for that card, `Queued` and deliverable.
    /// The wait's read and the stamp under the queue lock both judge by it.
    pub fn announces_to(&self, card: &AgentState, now: Timestamp) -> bool {
        self.sender.is_conversation()
            && self.body == MessageBody::Prompt
            && self.status == MessageStatus::Queued
            && self.is_deliverable(now)
            && self.same_agent_card(card)
    }

    /// Registration waits against an absent card, an end no later than enqueue, or a resumed
    /// row of a kind that reports its start on resume whose provider has not reported a session
    /// since the wrapper's resume stamp (`AgentState::resumed_provider_unreported`).
    pub(crate) fn awaiting_registration(&self, agents: &[AgentState]) -> bool {
        self.status == MessageStatus::Queued
            && self.register_by.is_some()
            && agents
                .iter()
                .filter(|agent| self.same_agent_card(agent))
                .all(|agent| {
                    agent
                        .ended_at
                        .is_some_and(|ended_at| ended_at <= self.enqueued_at)
                        || agent.resumed_provider_unreported()
                })
    }

    /// Whether delivery of this record waits for a resumed provider to report its own session
    /// start rather than only the timed delivery window: a resume follow-up carrying
    /// `register_by`, or a compaction command (`MessageBody::Command`) that can outrank one.
    pub(crate) fn awaits_resumed_provider(&self) -> bool {
        self.register_by.is_some() || self.body == MessageBody::Command
    }

    /// The receiver as the sender addressed it, or its card name when the record kept no address.
    pub(crate) fn receiver_address(&self) -> String {
        self.address.clone().unwrap_or_else(|| {
            format!(
                "@{}",
                self.agent_name.as_deref().unwrap_or(self.agent_id.as_str())
            )
        })
    }

    /// Why a resume follow-up fails once its resumed `kind` provider cannot take it: `what`
    /// happened, then a fresh launch to replace the child, since resending only resumes the same
    /// session again. The command keeps `<profile>` as a placeholder: a team role, an exact
    /// allowlist or a renamed profile can make any name the row stored refuse there.
    pub(crate) fn failed_resume_reason(&self, kind: &str, what: &str) -> String {
        format!(
            "{}'s resumed {kind} {what}; launch a fresh child with rimz subagents <profile> <task>",
            self.receiver_address()
        )
    }

    pub(crate) fn idle_compaction_lapsed(&self, agent: &AgentState) -> bool {
        matches!(self.status, MessageStatus::Queued | MessageStatus::Claimed)
            && self.same_agent_card(agent)
            && self.idle_since.is_some_and(|idle_since| {
                idle_compaction_edge(agent).is_some_and(|edge| edge > idle_since)
            })
    }

    /// The first premise `row`, the receiver's live row, shows broken, as the withdrawal reason:
    /// a lifespan past `now`, a ceiling compaction whose open turn no longer reads at or over its
    /// line (no row included), a compaction command the row has compacted since it was queued, a
    /// prompt later than the sender's copy, a turn edge after an idle compaction's decision, or a
    /// compaction continue its row no longer owes. The harness
    /// subjects (`about_run`, a fleet digest's joins, a stage visit) are judged on the
    /// `message` side, which calls this first.
    pub(crate) fn broken_row_premise(
        &self,
        row: Option<&AgentState>,
        now: Timestamp,
    ) -> Option<String> {
        if self.lifespan_over(now) {
            return Some("lifespan ended before delivery".to_owned());
        }
        if self.soft_compact == Some(SoftCompactStep::Continue)
            && row.is_none_or(|row| !self.is_owed_continue_of(row))
        {
            return Some("compaction continue cleared before delivery".to_owned());
        }
        if let Some(threshold) = self.premises.iter().find_map(|premise| match premise {
            Premise::OverCeiling { threshold } => Some(*threshold),
            _ => None,
        }) && !row.is_some_and(|row| {
            row.holds_open_turn()
                && row
                    .context_fill()
                    .and_then(crate::agents::context::reading::ContextFill::tokens)
                    .is_some_and(|tokens| tokens >= threshold)
        }) {
            return Some(
                "turn ended or context fell below the auto-compact ceiling before delivery"
                    .to_owned(),
            );
        }
        if let Some(quiet_since) = self.premises.iter().find_map(|premise| match premise {
            Premise::StillStalled { quiet_since } => Some(*quiet_since),
            _ => None,
        }) && !row.is_some_and(|row| {
            row.holds_open_turn()
                && row.quiet_since() <= quiet_since
                && row
                    .stall_interrupt
                    .as_ref()
                    .is_some_and(|mark| mark.message_id == self.message_id)
        }) {
            return Some(
                "turn moved, closed, or was already interrupted before delivery".to_owned(),
            );
        }
        let row = row?;
        if self.body == MessageBody::Command
            && row
                .compacted_at
                .is_some_and(|compacted_at| compacted_at > self.enqueued_at)
        {
            return Some("agent compacted before this compaction was typed".to_owned());
        }
        if row.ended_at.is_none() && self.idle_compaction_lapsed(row) {
            return Some("agent took a turn after this idle compaction was queued".to_owned());
        }
        self.premises
            .iter()
            .any(|premise| {
                matches!(premise, Premise::NotPromptedSince { last_prompt_at }
                    if row.last_prompt_at > *last_prompt_at)
            })
            .then(|| "agent was prompted after this message was queued".to_owned())
    }

    /// Drop the premises that end at RimZ's own key (`Premise::ends_at_key`); `true` when one
    /// was dropped.
    pub(crate) fn retire_premises_at_key(&mut self) -> bool {
        let before = self.premises.len();
        self.premises.retain(|premise| !premise.ends_at_key());
        self.premises.len() != before
    }

    /// Whether `row` still owes this record as its compaction continue: an older continue
    /// queued before the one the mark names is owed nothing.
    fn is_owed_continue_of(&self, row: &AgentState) -> bool {
        row.soft_compact_in_flight()
            && row
                .soft_compact
                .as_ref()
                .and_then(|mark| mark.continue_owed.as_ref())
                .is_some_and(|owed| owed.message_id == self.message_id)
    }

    /// The withdrawal reason when this record waits on a visit to `checkout`'s board other than
    /// the open one, the visit to `stage` that began at `started_at`.
    pub(crate) fn ended_stage_visit(
        &self,
        checkout: &std::path::Path,
        stage: &str,
        started_at: Option<Timestamp>,
    ) -> Option<String> {
        self.premises.iter().find_map(|premise| match premise {
            Premise::StageVisit {
                checkout: visited,
                stage: visit,
                started_at: visit_started_at,
            } if visited == checkout && (visit != stage || *visit_started_at != started_at) => {
                Some(format!("stage {visit} ended before delivery"))
            }
            _ => None,
        })
    }

    /// The withdrawal reason when this record warns about a message that `still_waiting` no
    /// longer finds waiting to be typed.
    pub(crate) fn outlived_original(
        &self,
        still_waiting: impl Fn(&MessageId) -> bool,
    ) -> Option<String> {
        self.premises.iter().find_map(|premise| match premise {
            Premise::StillQueued { message_id } if !still_waiting(message_id) => Some(format!(
                "message {message_id} left the queue before this warning"
            )),
            _ => None,
        })
    }

    /// The withdrawal reason when this record compacts for a hand-off that `row` no longer
    /// needs: no reading at or over the threshold (an unknown one included), or a known cache
    /// lifetime elapsed since the row's last request. An unknown lifetime or request holds, and
    /// so does an open turn (`AgentState::holds_open_turn`), whose end is the reading that
    /// counts: a sweep judges a queue head every delivery window, mid-turn included.
    pub(crate) fn lapsed_hand_off(
        &self,
        row: &AgentState,
        cache_lifetime: impl FnOnce(&AgentState) -> Option<std::time::Duration>,
        now: Timestamp,
    ) -> Option<String> {
        let threshold = self.hand_off_threshold()?;
        if row.holds_open_turn() {
            return None;
        }
        // As idle compaction reads it: a reading the last typed compaction left is stuck.
        let over = row
            .context_fill()
            .and_then(crate::agents::context::reading::ContextFill::tokens)
            .is_some_and(|tokens| {
                tokens >= threshold && row.last_compact_command_tokens != Some(tokens)
            });
        if !over {
            return Some("agent is no longer over the hand-off limit".to_owned());
        }
        let cold_at = cache_lifetime(row)
            .zip(row.last_request_at())
            .and_then(|(lifetime, request)| request.checked_add(lifetime).ok());
        cold_at
            .is_some_and(|cold_at| now >= cold_at)
            .then(|| "agent's prompt cache went cold before the compaction was typed".to_owned())
    }

    fn hand_off_threshold(&self) -> Option<u64> {
        self.premises.iter().find_map(|premise| match premise {
            Premise::OverHandOffLimit { threshold } => Some(*threshold),
            _ => None,
        })
    }

    /// Whether the record holds only while some premise does, in the new field or in one of the
    /// older fields that store a premise.
    pub(crate) fn carries_premise(&self) -> bool {
        !self.premises.is_empty()
            || self.idle_since.is_some()
            || self.about_run.is_some()
            || self.soft_compact == Some(SoftCompactStep::Continue)
            || self.body == MessageBody::Command
            || matches!(&self.sender, MessageSender::Harness { notice } if notice.awaits_join())
    }

    /// The earliest lifespan premise's deadline.
    fn lifespan_until(&self) -> Option<Timestamp> {
        self.premises
            .iter()
            .filter_map(|premise| match premise {
                Premise::Lifespan { until } => Some(*until),
                _ => None,
            })
            .min()
    }

    pub(super) fn lifespan_over(&self, now: Timestamp) -> bool {
        self.lifespan_until().is_some_and(|until| now >= until)
    }

    pub fn is_ready(&self, now: Timestamp) -> bool {
        self.not_before.is_none_or(|not_before| not_before <= now)
    }

    pub fn after_met(&self) -> bool {
        self.after
            .iter()
            .all(|condition| condition.met_at.is_some())
    }

    pub fn when_met(&self) -> bool {
        self.when.iter().all(|condition| condition.met_at.is_some())
    }

    pub fn conditions_met(&self) -> bool {
        self.after_met() && self.when_met()
    }

    pub fn is_deliverable(&self, now: Timestamp) -> bool {
        self.soft_compact != Some(SoftCompactStep::WrapUp)
            && self.is_ready(now)
            && self.conditions_met()
            && !self.expired(now)
            && !self.lifespan_over(now)
    }

    pub(crate) fn is_open_and_due(&self, now: Timestamp) -> bool {
        self.status.is_open() && self.is_deliverable(now)
    }

    pub fn perishable(&self) -> bool {
        self.body == MessageBody::Command && self.automated && self.hand_off_threshold().is_none()
    }

    pub fn expires_at(&self) -> Option<Timestamp> {
        self.perishable()
            .then(|| self.enqueued_at + command_validity())
    }

    pub fn expired(&self, now: Timestamp) -> bool {
        self.status == MessageStatus::Queued && self.expires_at().is_some_and(|at| now >= at)
    }

    /// Shared reconciliation and read-side deadline, including any hold's deferral.
    pub fn sent_reconcile_deadline(&self) -> Option<Timestamp> {
        (self.status == MessageStatus::Sent).then(|| {
            self.retry_after.unwrap_or_else(|| {
                self.last_sent_at.unwrap_or(self.updated_at) + self.body.delivery_window()
            })
        })
    }

    /// Read-side mirror of the reconciler's deadline, including any hold's deferral.
    /// FIFO and acknowledgement selection use this deadline alone; wake-in-flight
    /// readers also honour [`Self::held_by_compaction`].
    pub(crate) fn sent_hold_expired(&self, now: Timestamp) -> bool {
        self.sent_reconcile_deadline()
            .is_some_and(|deadline| now >= deadline)
    }

    /// Whether the receiver's open compaction bracket holds this `Sent` write.
    pub(crate) fn held_by_compaction(&self, agent: &AgentState) -> bool {
        self.status == MessageStatus::Sent
            && agent.compacting_since.is_some()
            && self.same_agent_card(agent)
    }

    /// Whether a prior unconfirmed pane write can still be acknowledged.
    ///
    /// Submitted text proves consumption regardless of elapsed time. A queued
    /// record has no competing write; a new claim supersedes this state.
    pub fn awaiting_late_ack(&self) -> bool {
        self.status == MessageStatus::Queued
            && self.unconfirmed_sends > 0
            && self.last_sent_at.is_some()
    }

    /// Next time the elder should sweep this record, or `None` if it arms nothing.
    ///
    /// Queued [`DeliveryGate::Resume`] records arm only a lifespan's end: [`queue_head`] excludes
    /// their control lane. Every queued record arms its lifespan's end, which the reconciler
    /// withdraws at. `queue_wake_deadline` adds active typing holds and expired-hold
    /// retries for replay and resume records. Claimed and sent resume records still arm recovery.
    /// Steer-only reminders arm cleanup after the claim TTL, including while queued.
    pub fn wake_deadline(&self, now: Timestamp) -> Option<Timestamp> {
        match self.status {
            MessageStatus::Queued if self.soft_compact == Some(SoftCompactStep::WrapUp) => {
                Some(self.updated_at + CLAIM_TTL)
            }
            MessageStatus::Queued if self.gate == DeliveryGate::Resume => self.lifespan_until(),
            MessageStatus::Queued => {
                let deadline = self
                    .not_before
                    .filter(|not_before| *not_before > now)
                    .or(self.retry_after)
                    .unwrap_or(self.updated_at);
                Some(
                    self.expires_at()
                        .into_iter()
                        .chain(self.lifespan_until())
                        .chain(self.register_by.filter(|register_by| *register_by > now))
                        .fold(deadline, Timestamp::min),
                )
            }
            MessageStatus::Sent => self.sent_reconcile_deadline(),
            MessageStatus::Claimed => {
                Some(self.last_attempt_at.unwrap_or(self.updated_at) + CLAIM_TTL)
            }
            _ => None,
        }
    }

    pub fn batchable(&self) -> bool {
        self.body == MessageBody::Prompt
            && !self.forced_keepalive
            && self.soft_compact != Some(SoftCompactStep::Continue)
            && !matches!(
                self.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::StallInterrupt
                }
            )
            && !opens_slash_command(&self.text)
    }

    /// Whether an unconfirmed `Sent` record may be requeued by stale-message
    /// reconciliation. Commands and stall-interrupt notes are never resent:
    /// typing a second slash command or second stall interrupt would double-act
    /// on a turn that may still be running.
    pub(in crate::store) fn resends_unconfirmed(&self) -> bool {
        self.body.resends_unconfirmed()
            && !matches!(
                self.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::StallInterrupt
                }
            )
    }
}

/// Queue precedence within a card's lane: a forced keepalive, then a compaction
/// command, then every other record, then a compaction continue. Within one
/// rank, `msg_` id string order is FIFO order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum DeliveryRank {
    ForcedKeepalive,
    CompactionCommand,
    Ordinary,
    CompactionContinue,
}

fn delivery_rank(message: &MessageRecord) -> DeliveryRank {
    if message.forced_keepalive {
        DeliveryRank::ForcedKeepalive
    } else if message.body == MessageBody::Command {
        DeliveryRank::CompactionCommand
    } else if message.soft_compact == Some(SoftCompactStep::Continue) {
        DeliveryRank::CompactionContinue
    } else {
        DeliveryRank::Ordinary
    }
}

fn queue_order_key(message: &MessageRecord) -> (DeliveryRank, &str) {
    (delivery_rank(message), message.message_id.as_str())
}

/// Whether pasted text reaches the composer as a slash command: a slash-led message rides alone
/// and is submitted with its receiver's command keys, since a queue key can complete it in the
/// slash popup instead.
pub fn opens_slash_command(text: &str) -> bool {
    text.trim_start().starts_with('/')
}

/// Idle-compaction edge shared by stamping and lapse checks, excluding keepalive pings.
/// A reset at rest advances it: a re-registration moves `turn_started_at` alone, and a
/// compaction closing its bracket stamps both turn stamps at the close.
/// A prompt resuming a parked row advances neither field until its Stop.
pub(crate) fn idle_compaction_edge(agent: &AgentState) -> Option<Timestamp> {
    agent.turn_started_at.max(agent.turn_ended_at)
}

pub fn gate_open(gate: DeliveryGate, status: AgentStatus) -> bool {
    match gate {
        DeliveryGate::Done => matches!(
            status,
            AgentStatus::Idle | AgentStatus::Success | AgentStatus::Sleeping
        ),
        DeliveryGate::Any => matches!(
            status,
            AgentStatus::Idle | AgentStatus::Success | AgentStatus::Sleeping | AgentStatus::Failed
        ),
        DeliveryGate::Resume => status == AgentStatus::Paused,
    }
}

pub fn format_dwell(secs: u64) -> String {
    for (unit, unit_secs) in [("d", 86_400), ("h", 3_600), ("m", 60)] {
        if secs >= unit_secs && secs.is_multiple_of(unit_secs) {
            return format!("{}{unit}", secs / unit_secs);
        }
    }
    format!("{secs}s")
}

/// The next ordinary queued message to deliver for one logical agent card at a
/// turn boundary, ordered by rank (forced keepalive, compaction command,
/// ordinary record, compaction continue) and then `msg_` id. Queue order spans
/// a card's provisional `launch_*` id and the session id it registers as, so
/// pass the stable `agent_name` when known: a message queued before
/// registration still sorts ahead of one queued after. It also spans every
/// session of the agent, of any kind, when the card carries the agent's launch.
/// Hidden resume nudges live in a separate control lane.
pub fn queue_head<'a>(
    pending: impl IntoIterator<Item = &'a MessageRecord>,
    card: AgentCardRef<'_>,
    now: Timestamp,
) -> Option<&'a MessageRecord> {
    pending
        .into_iter()
        .filter(|message| {
            message.status == MessageStatus::Queued
                && message.gate != DeliveryGate::Resume
                && message.same_card(card)
                && message.is_deliverable(now)
        })
        .min_by_key(|message| queue_order_key(message))
}

/// Earliest FIFO-head, independent cleanup, schedule, condition, or recovery wake.
pub(super) fn queue_wake_deadline(pending: &[MessageRecord], now: Timestamp) -> Option<Timestamp> {
    pending
        .iter()
        .filter_map(|message| {
            let follower = message.status == MessageStatus::Queued
                && message.gate != DeliveryGate::Resume
                && message.is_deliverable(now)
                && queue_head(pending.iter(), message.card_ref(), now)
                    .is_some_and(|head| head.message_id != message.message_id);
            let deadline = if follower {
                message
                    .expires_at()
                    .into_iter()
                    .chain(message.lifespan_until())
                    .chain(message.register_by.filter(|deadline| *deadline > now))
                    .min()
            } else {
                message.wake_deadline(now)
            };
            deadline
                .into_iter()
                .chain(
                    message
                        .typing_hold
                        .filter(|_| message.status == MessageStatus::Queued)
                        .and_then(|hold| {
                            if hold.until > now {
                                Some(hold.until)
                            } else if hold.replay.is_some() || message.gate == DeliveryGate::Resume
                            {
                                message.retry_after.or(Some(hold.until))
                            } else {
                                None
                            }
                        }),
                )
                .min()
        })
        .min()
}

fn holds_boundary(message: &MessageRecord, now: Timestamp) -> bool {
    message.soft_compact != Some(SoftCompactStep::WrapUp)
        && (message.status.is_open()
            || (message.status == MessageStatus::Sent
                && message.body == MessageBody::Prompt
                && !message.sent_hold_expired(now)))
}

pub(crate) fn fresh_boundary_blocker<'a>(
    pending: impl Iterator<Item = &'a MessageRecord> + Clone,
    card: AgentCardRef<'_>,
    now: Timestamp,
) -> Option<&'a MessageRecord> {
    queue_head(pending.clone(), card, now)
        .filter(|head| head.soft_compact != Some(SoftCompactStep::Continue))
        .or_else(|| in_flight_claim(pending, card, now))
}

/// A non-`Resume` unexpired claim or `Sent` prompt a fresh boundary send parks behind.
pub(crate) fn in_flight_claim<'a>(
    pending: impl IntoIterator<Item = &'a MessageRecord>,
    card: AgentCardRef<'_>,
    now: Timestamp,
) -> Option<&'a MessageRecord> {
    pending.into_iter().find(|message| {
        holds_boundary(message, now)
            && message.gate != DeliveryGate::Resume
            && message.same_card(card)
            && (message.status == MessageStatus::Sent
                || (message.status == MessageStatus::Claimed
                    && !claim_expired(message.last_attempt_at, now)))
    })
}

/// Highest-precedence ready record ahead of `candidate` in the same
/// logical-card lane. Callers choose what readiness means: Store claims use
/// durable stamps, while diagnosis can use currently true dynamic conditions
/// for the candidate.
pub(crate) fn older_ready_blocker<'a>(
    pending: impl IntoIterator<Item = &'a MessageRecord>,
    candidate: &MessageRecord,
    now: Timestamp,
    ready: impl Fn(&MessageRecord) -> bool,
) -> Option<&'a MessageRecord> {
    pending
        .into_iter()
        .filter(|message| {
            holds_boundary(message, now)
                && message.same_card(candidate.card_ref())
                && same_delivery_lane(candidate.gate, message.gate)
                && ahead_in_fifo(message, candidate)
                && (message.status == MessageStatus::Sent || ready(message))
        })
        .min_by_key(|message| queue_order_key(message))
}

/// Whether `other` holds `candidate`'s place in their lane. Records order by
/// `queue_order_key` (forced keepalive, compaction command, ordinary record,
/// compaction continue, then id); in addition, an in-flight (`Claimed` or
/// `Sent`) record with a smaller id holds a candidate of any rank.
fn ahead_in_fifo(other: &MessageRecord, candidate: &MessageRecord) -> bool {
    if other.message_id == candidate.message_id {
        return false;
    }
    queue_order_key(other) < queue_order_key(candidate)
        || (other.status != MessageStatus::Queued
            && other.message_id.as_str() < candidate.message_id.as_str())
}

pub(crate) fn same_delivery_lane(candidate: DeliveryGate, queued: DeliveryGate) -> bool {
    match candidate {
        DeliveryGate::Resume => queued == DeliveryGate::Resume,
        DeliveryGate::Done | DeliveryGate::Any => queued != DeliveryGate::Resume,
    }
}

/// Select one claimable boundary batch from live records already ordered by
/// message id. Returned indices retain that source order. Queued compaction
/// continues never join a batch and are stepped over during follower selection;
/// a [`crate::agents::CompactContinuation::InlineNextPrompt`] command claims its
/// continue only when no other open record ranks between the two.
pub(crate) fn delivery_batch_indices(
    live: &[MessageRecord],
    target_id: &MessageId,
    status: AgentStatus,
    now: Timestamp,
) -> Option<Vec<usize>> {
    let head_index = live
        .iter()
        .position(|message| message.message_id == *target_id)?;
    let head = &live[head_index];
    if head.status != MessageStatus::Queued
        || !head.is_deliverable(now)
        || (!head.forced_keepalive && head.typing_hold.is_some_and(|hold| hold.until > now))
        || !claim_expired(head.last_attempt_at, now)
        || live.iter().any(|message| {
            holds_boundary(message, now)
                && message.same_card(head.card_ref())
                && same_delivery_lane(head.gate, message.gate)
                && ahead_in_fifo(message, head)
                && (message.status == MessageStatus::Sent || message.is_deliverable(now))
        })
    {
        return None;
    }

    let mut selected = vec![head_index];
    if head.gate == DeliveryGate::Resume {
        return Some(selected);
    }
    if head.body == MessageBody::Command {
        if next_prompt_compact_kind(&head.kind)
            && let Some((index, candidate)) = live
                .iter()
                .enumerate()
                .filter(|(_, message)| {
                    queue_order_key(message) > queue_order_key(head)
                        && message.status.is_open()
                        && message.same_card(head.card_ref())
                        && same_delivery_lane(head.gate, message.gate)
                        && message.is_deliverable(now)
                })
                .min_by_key(|(_, message)| queue_order_key(message))
            && is_command_continue_tail(head, candidate)
            && claim_expired(candidate.last_attempt_at, now)
            && candidate.typing_hold.is_none_or(|hold| hold.until <= now)
            && candidate.force == head.force
            && gate_open(candidate.gate, status)
        {
            selected.push(index);
        }
        return Some(selected);
    }
    if !head.batchable() {
        return Some(selected);
    }
    for (index, candidate) in live
        .iter()
        .enumerate()
        .skip(head_index + 1)
        .filter(|(_, message)| {
            message.status.is_open()
                && message.same_card(head.card_ref())
                && same_delivery_lane(head.gate, message.gate)
                && message.is_deliverable(now)
        })
    {
        if candidate.soft_compact == Some(SoftCompactStep::Continue)
            && candidate.status == MessageStatus::Queued
        {
            continue;
        }
        if !claim_expired(candidate.last_attempt_at, now)
            || candidate.typing_hold.is_some_and(|hold| hold.until > now)
            || !batch_compatible(head, candidate, status)
        {
            break;
        }
        selected.push(index);
    }
    Some(selected)
}

/// Select the record(s) to claim for an explicit steer of `target_id`. For a compaction command
/// on a [`crate::agents::CompactContinuation::InlineNextPrompt`] kind, also claims its queued
/// continue tail even past an intervening boundary record so the steer folds onto one line, a
/// hard compaction's continue owed past the stop (`MessageRecord::past_stop`) included.
pub(in crate::store) fn steer_batch_indices(
    live: &[MessageRecord],
    target_id: &MessageId,
    now: Timestamp,
) -> Option<Vec<usize>> {
    let head_index = live.iter().position(|message| {
        message.message_id == *target_id && message.status == MessageStatus::Queued
    })?;
    let head = &live[head_index];
    if !claim_expired(head.last_attempt_at, now) {
        return None;
    }
    let mut selected = vec![head_index];
    if head.body == MessageBody::Command
        && next_prompt_compact_kind(&head.kind)
        && let Some((index, _)) = live.iter().enumerate().find(|(index, candidate)| {
            *index != head_index
                && candidate.status == MessageStatus::Queued
                && candidate.same_card(head.card_ref())
                && is_command_continue_tail(head, candidate)
                && claim_expired(candidate.last_attempt_at, now)
                && candidate.typing_hold.is_none_or(|hold| hold.until <= now)
        })
    {
        selected.push(index);
    }
    Some(selected)
}

pub(crate) fn next_prompt_compact_kind(kind: &AgentKind) -> bool {
    crate::agents::plan_compact(kind, crate::agents::CompactRequest::Plain)
        .recipe()
        .is_some_and(|recipe| {
            recipe.continuation == crate::agents::CompactContinuation::InlineNextPrompt
        })
}

fn is_command_continue_tail(head: &MessageRecord, candidate: &MessageRecord) -> bool {
    head.body == MessageBody::Command
        && candidate.body == MessageBody::Prompt
        && candidate.soft_compact == Some(SoftCompactStep::Continue)
        && candidate.follows_command.as_ref() == Some(&head.message_id)
}

fn batch_compatible(head: &MessageRecord, candidate: &MessageRecord, status: AgentStatus) -> bool {
    candidate.batchable() && candidate.force == head.force && gate_open(candidate.gate, status)
}

pub fn command_validity() -> Duration {
    env_ms(COMMAND_VALIDITY_ENV).unwrap_or(DEFAULT_COMMAND_VALIDITY)
}

pub(crate) fn env_ms(key: &str) -> Option<Duration> {
    crate::utils::env::var(key)
        .ok()?
        .parse::<u64>()
        .ok()
        .map(Duration::from_millis)
}

pub fn claim_expired(last_attempt_at: Option<Timestamp>, now: Timestamp) -> bool {
    let Some(last) = last_attempt_at else {
        return true;
    };
    let age = now.duration_since(last);
    age.is_negative() || (age.as_secs() as u64) >= CLAIM_TTL.as_secs()
}

/// The sender class named by a structured message header. Notices retain the
/// writer's vocabulary, including unknown notice types from `@rimz`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeaderKind {
    Agent,
    Notice(HarnessNotice),
}

fn classify_header_start(line: &str, from: Option<&str>) -> Option<HeaderKind> {
    let token = match line {
        "Type: AGENT_MESSAGE" => return Some(HeaderKind::Agent),
        _ => line.strip_prefix("Type: ")?,
    };
    let mut bytes = token.bytes();
    if !bytes.next()?.is_ascii_uppercase()
        || !bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return None;
    }
    let notice =
        serde_json::from_value(serde_json::Value::String(token.to_ascii_lowercase())).ok()?;
    if matches!(notice, HarnessNotice::Other(_)) && from != Some("From: @rimz") {
        return None;
    }
    Some(HeaderKind::Notice(notice))
}

/// What a `From:` line ends with when its sender asked for a message back.
pub(crate) const REPLY_WANTED_MARK: &str = ", wants a reply";

/// Split a delivered prompt into its structured header and body.
///
/// The handle keeps its leading `@` and any `#channel` suffix. The user's own
/// text, system text and `--no-from` text carry no header. Unknown uppercase
/// notice types require exactly `From: @rimz`.
pub fn parse_message_header(text: &str) -> Option<(HeaderKind, String, String)> {
    let (kind, rest) = text.split_once('\n')?;
    let (from, rest) = rest.split_once('\n')?;
    let kind = classify_header_start(kind, Some(from))?;
    let handle = parse_sender_handle(from.strip_prefix("From: @")?)?;
    let body = rest.strip_prefix("Content:\n")?;
    Some((kind, format!("@{handle}"), body.to_owned()))
}

fn parse_sender_handle(from: &str) -> Option<&str> {
    let from = from.strip_suffix(REPLY_WANTED_MARK).unwrap_or(from);
    let handle = if let Some((handle, label)) = from.split_once(" (") {
        let label = label.strip_suffix(')')?;
        if label.is_empty()
            || label
                .chars()
                .any(|ch| ch.is_whitespace() || matches!(ch, '(' | ')'))
        {
            return None;
        }
        handle
    } else {
        from
    };
    (!handle.is_empty() && !handle.chars().any(char::is_whitespace)).then_some(handle)
}

/// Split a batched pane paste at blank lines followed by a recognized message
/// type. Unknown notice types also require the next line to be `From: @rimz`,
/// using the same recognition rule as [`parse_message_header`].
pub fn split_batched_prompt(text: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0;
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find("\n\n") {
        let boundary = cursor + relative;
        let mut next_start = boundary + 2;
        while text[next_start..].starts_with('\n') {
            next_start += 1;
        }
        let mut lines = text[next_start..].split('\n');
        if classify_header_start(lines.next().unwrap_or_default(), lines.next()).is_some() {
            segments.push(&text[start..boundary]);
            start = next_start;
        }
        cursor = next_start;
    }
    if segments.is_empty() {
        vec![text]
    } else {
        segments.push(&text[start..]);
        segments
    }
}

/// True when every section has an agent or harness header; leading bare text,
/// which is where a paste puts the user's own messages ([`paste_order`]) and
/// where composer text sits, makes the prompt the user's. Text appended to a
/// header's body remains part of that message.
pub(crate) fn prompt_is_harness_delivered(prompt: &str) -> bool {
    if prompt.trim().is_empty() {
        return false;
    }
    classify_submitted_prompt(prompt, &[], &[])
        .into_iter()
        .all(|section| section.origin != SectionOrigin::Human)
}

/// True when every section of a non-blank prompt is a `CACHE_KEEPALIVE` notice, so the turn it
/// opens is no work of the agent's.
pub fn prompt_is_keepalive_only(prompt: &str) -> bool {
    !prompt.trim().is_empty()
        && split_batched_prompt(prompt).into_iter().all(|section| {
            parse_message_header(section.trim_start())
                .is_some_and(|(kind, ..)| kind == HeaderKind::Notice(HarnessNotice::CacheKeepalive))
        })
}

/// How the lifecycle reads an observation: a state snapshot first, then a
/// keepalive-only prompt's edge, else an ordinary edge.
pub(super) fn transition_mode(observation: &AgentLifecycleObservation) -> TransitionMode {
    let prompt = observation.prompt.as_deref();
    match (observation.is_state_snapshot(), prompt) {
        (true, _) => TransitionMode::Snapshot,
        (false, Some(prompt)) if prompt_is_keepalive_only(prompt) => TransitionMode::KeepaliveEdge,
        _ => TransitionMode::Edge,
    }
}

/// True when every section of a non-blank prompt is a `WAIT` or `SIGNAL` wake notice.
pub(crate) fn prompt_is_wake_only(prompt: &str) -> bool {
    !prompt.trim().is_empty()
        && split_batched_prompt(prompt).into_iter().all(|section| {
            parse_message_header(section.trim_start()).is_some_and(|(kind, ..)| {
                matches!(
                    kind,
                    HeaderKind::Notice(HarnessNotice::Wait | HarnessNotice::Signal)
                )
            })
        })
}

/// True when a submitted prompt carries at least one non-empty section that is neither a
/// `STALL_INTERRUPT` nor a `CACHE_KEEPALIVE` notice, re-arming the per-turn stall-interrupt mark.
pub(in crate::store) fn prompt_rearms_stall_interrupt(prompt: &str) -> bool {
    !prompt.trim().is_empty()
        && split_batched_prompt(prompt)
            .into_iter()
            .filter(|section| !section.trim().is_empty())
            .any(|section| {
                !parse_message_header(section.trim_start()).is_some_and(|(kind, ..)| {
                    matches!(
                        kind,
                        HeaderKind::Notice(
                            HarnessNotice::StallInterrupt | HarnessNotice::CacheKeepalive
                        )
                    )
                })
            })
}

/// A classified section and the queue record that supplied it, when known.
pub struct PromptSection<'a> {
    pub text: String,
    pub origin: SectionOrigin,
    pub record: Option<&'a MessageRecord>,
}

/// Whether a root, unsupervised turn was opened by human input rather than a
/// delivery. The raw payload retains task notices that sanitized prompt text
/// omits.
pub fn human_opened_turn(
    observation: &crate::agents::AgentLifecycleObservation,
    payload: &serde_json::Value,
    sections: &[PromptSection<'_>],
    delivered: &[MessageRecord],
    supervised: bool,
) -> bool {
    if !matches!(
        observation.signal,
        crate::agents::LifecycleSignal::TurnStarted { .. }
    ) || observation.parent_agent_id.is_some()
        || supervised
        || crate::agents::payload::is_task_notification_turn(payload)
    {
        return false;
    }
    // Without readable prompt text, a confirmed delivery is the only evidence
    // that something other than the human opened the turn.
    if sections.is_empty() {
        return delivered.is_empty() || delivered.iter().any(MessageRecord::is_user_input);
    }
    sections.iter().any(|section| {
        section.origin == SectionOrigin::Human
            && section.record.is_none_or(MessageRecord::is_user_input)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn human_answer_for_prompt_sections<'a>(
    paths: &crate::disk::paths::StatePaths,
    kind: &AgentKind,
    agent_id: &AgentSessionId,
    at: Timestamp,
    signal: &crate::agents::LifecycleSignal,
    waiting_cleared: bool,
    sections: &[PromptSection<'_>],
    mut effective_origin: impl FnMut(usize) -> &'a SectionOrigin,
    existing_answer_id: impl FnOnce() -> Option<crate::ids::AskId>,
    is_auto_approved: impl FnOnce(&crate::ids::AskId) -> bool,
) -> Option<(usize, crate::ids::AskId)> {
    if !matches!(
        signal,
        crate::agents::LifecycleSignal::TurnStarted { .. }
            | crate::agents::LifecycleSignal::CompactionEnded { failed: false, .. }
    ) || sections.is_empty()
    {
        return None;
    }
    let answer_index = sections
        .iter()
        .enumerate()
        .find(|(index, section)| {
            section.record.is_none() && *effective_origin(*index) == SectionOrigin::Human
        })
        .map(|(index, _)| index)?;
    let ask_id = waiting_cleared
        .then(|| {
            crate::transcript::latest_open_ask_at(paths, kind, agent_id, at)
                .ok()
                .flatten()
                .and_then(|ask| ask.id)
        })
        .flatten()
        .or_else(existing_answer_id)?;
    (!is_auto_approved(&ask_id)).then_some((answer_index, ask_id))
}

/// Classify submitted text against confirmed records and the pre-ack in-flight view.
/// Every notice header uses the same origin mapping as its recorded sender;
/// unknown uppercase types from exactly `From: @rimz` are notices too.
/// Human is the residue when neither a header nor a record accounts for the text.
pub fn classify_submitted_prompt<'a>(
    prompt: &str,
    delivered: &[&'a MessageRecord],
    in_flight: &[&'a MessageRecord],
) -> Vec<PromptSection<'a>> {
    // The in-flight lookup consumes its match, as the `delivered` cursor does:
    // two sections carrying the same text are two records, and binding both to
    // the first would stamp one `message_id` on two entries.
    let mut unmatched = in_flight.to_vec();
    classify_submitted_prompt_with_pool(prompt, delivered, &mut unmatched)
}

/// Same as [`classify_submitted_prompt`], consuming in-flight matches from a caller-owned
/// `unmatched` pool so consecutive calls across one prompt never bind one record to two sections.
pub fn classify_submitted_prompt_with_pool<'a>(
    prompt: &str,
    delivered: &[&'a MessageRecord],
    unmatched: &mut Vec<&'a MessageRecord>,
) -> Vec<PromptSection<'a>> {
    let delivered = paste_order(delivered.iter().copied());
    let aligned = align_submitted_prompt(prompt, &delivered);
    let batch_aligned = aligned.is_some();
    let segments = if let Some((leading, aligned, trailing)) = aligned {
        leading
            .into_iter()
            .map(|text| (text, false))
            .chain(aligned.into_iter().map(|text| (text, true)))
            .chain(trailing.into_iter().map(|text| (text, false)))
            .collect::<Vec<_>>()
    } else {
        split_batched_prompt(prompt)
            .into_iter()
            .map(|text| (text, false))
            .collect()
    };
    let mut cursor = 0;
    let mut sections = Vec::new();
    for (segment, aligned_record) in segments {
        let header = parse_message_header(segment.trim_start());
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let (text, origin) = match header {
            Some((header, sender, body)) => {
                let origin = match header {
                    HeaderKind::Agent => SectionOrigin::Agent(sender),
                    HeaderKind::Notice(notice) => notice.section_origin(sender),
                };
                (body.trim_end().to_owned(), Some(origin))
            }
            None => (segment.to_owned(), None),
        };
        let matched = if aligned_record {
            delivered.get(cursor).map(|record| (0, *record))
        } else if !batch_aligned {
            delivered[cursor..]
                .iter()
                .copied()
                .enumerate()
                .find(|(_, record)| record.text == text)
        } else {
            None
        };
        let record = if let Some((offset, record)) = matched {
            cursor += offset + 1;
            Some(record)
        } else if origin.is_none() {
            unmatched
                .iter()
                .position(|record| record.ships_headerless() && record.text.trim() == text)
                .map(|index| unmatched.remove(index))
        } else {
            None
        };
        let origin = origin
            .or_else(|| record.map(|record| record.sender.section_origin()))
            .unwrap_or(SectionOrigin::Human);
        sections.push(PromptSection {
            text,
            origin,
            record,
        });
    }
    sections
}

/// The order a batch given in queue order is pasted in: the user's own prompts
/// first, so their bare text never runs on under another member's header, then
/// every other member; each group keeps its queue order.
pub(crate) fn paste_order<'a>(
    batch: impl IntoIterator<Item = &'a MessageRecord>,
) -> Vec<&'a MessageRecord> {
    let (user, rest): (Vec<_>, Vec<_>) = batch
        .into_iter()
        .partition(|record| record.sender == MessageSender::Human);
    user.into_iter().chain(rest).collect()
}

/// Align one submitted pane paste with the records written as its batch.
///
/// `records` come in queue order and are matched in `paste_order`, which is
/// the order of the returned segments. Record text supplies the otherwise
/// ambiguous boundaries between adjacent messages. Agent-, subagent-, and
/// harness-authored records consume their rendered headers; the user's and
/// system records stay verbatim. Interior record whitespace matches verbatim;
/// only the paste's outer first/last whitespace follows hook normalization.
/// Composer text around an intact batch is returned separately; a batch led by
/// a user record matches only where no recognized header line comes before it,
/// so the user's text inside another sender's block is not its paste, and a
/// batch led by a system record must be the whole prompt.
pub fn align_submitted_prompt<'a>(
    prompt: &'a str,
    records: &[&MessageRecord],
) -> Option<(Option<&'a str>, Vec<&'a str>, Option<&'a str>)> {
    let records = paste_order(records.iter().copied());
    let first = records.first()?;
    let prompt = prompt.trim();
    let anchor = match &first.sender {
        MessageSender::Agent { .. } => "Type: AGENT_MESSAGE\nFrom: @".to_owned(),
        MessageSender::Subagent { .. } => "Type: SUBAGENT_REPORT\nFrom: @".to_owned(),
        MessageSender::Harness { notice } => {
            format!("Type: {}\nFrom: @rimz\nContent:\n", notice.header_type())
        }
        MessageSender::Human => first.text.trim().to_owned(),
        MessageSender::System => {
            let (segments, trailing) = align_submitted_prompt_from(prompt, &records)?;
            return trailing.is_empty().then_some((None, segments, None));
        }
    };
    if anchor.is_empty() {
        return None;
    }
    for (start, _) in prompt.match_indices(&anchor) {
        // A header before this occurrence is before every later one too.
        if first.sender == MessageSender::Human && header_line_before(prompt, start) {
            break;
        }
        let Some((segments, trailing)) = align_submitted_prompt_from(&prompt[start..], &records)
        else {
            continue;
        };
        return Some((
            nonempty_trimmed(&prompt[..start]),
            segments,
            nonempty_trimmed(trailing),
        ));
    }
    None
}

/// Whether a line starting before `end` opens a recognized header, read with
/// the line after it as `split_batched_prompt` reads one.
fn header_line_before(prompt: &str, end: usize) -> bool {
    let line_starts = std::iter::once(0).chain(
        prompt[..end]
            .match_indices('\n')
            .map(|(index, _)| index + 1),
    );
    line_starts.take_while(|&start| start < end).any(|start| {
        let mut lines = prompt[start..].split('\n');
        classify_header_start(lines.next().unwrap_or_default(), lines.next()).is_some()
    })
}

fn align_submitted_prompt_from<'a>(
    prompt: &'a str,
    records: &[&MessageRecord],
) -> Option<(Vec<&'a str>, &'a str)> {
    let mut remaining = prompt;
    let mut segments = Vec::with_capacity(records.len());
    for (index, record) in records.iter().enumerate() {
        let segment = remaining;
        let mut body = segment;
        match &record.sender {
            MessageSender::Agent { .. } => {
                let attributed = body.strip_prefix("Type: AGENT_MESSAGE\nFrom: @")?;
                let (handle, text) = attributed.split_once("\nContent:\n")?;
                parse_sender_handle(handle)?;
                body = text;
            }
            MessageSender::Subagent { .. } => {
                let attributed = body.strip_prefix("Type: SUBAGENT_REPORT\nFrom: @")?;
                let (handle, text) = attributed.split_once("\nContent:\n")?;
                parse_sender_handle(handle)?;
                body = text;
            }
            MessageSender::Harness { notice } => {
                let header = format!("Type: {}\nFrom: @rimz\nContent:\n", notice.header_type());
                body = body.strip_prefix(&header)?;
            }
            MessageSender::Human | MessageSender::System => {}
        }
        let first = index == 0;
        let last = index + 1 == records.len();
        if first {
            body = body.trim_start();
        }
        let expected = match (first, last) {
            (true, true) => record.text.trim(),
            (true, false) => record.text.trim_start(),
            (false, true) => record.text.trim_end(),
            (false, false) => record.text.as_str(),
        };
        if expected.is_empty() {
            return None;
        }
        let after_text = body.strip_prefix(expected)?;
        if last {
            let segment_end = segment.len() - after_text.len();
            segments.push(segment[..segment_end].trim());
            return Some((segments, after_text));
        }
        let after_join = after_text.strip_prefix("\n\n")?;
        let segment_end = segment.len() - after_text.len();
        segments.push(segment[..segment_end].trim());
        remaining = after_join;
    }
    None
}

fn nonempty_trimmed(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
pub(crate) mod tests;
