use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::context::reading::ContextFill;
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

const DEFAULT_DELIVERY_WINDOW: Duration = Duration::from_secs(30);
const DELIVERY_WINDOW_ENV: &str = "RIMZ_MESSAGE_DELIVERY_WINDOW_MS";
pub(crate) const QUEUED_NOTICE_IDLE_DELAY: Duration = Duration::from_secs(5 * 60);
pub(crate) const QUEUED_NOTICE_IDLE_ENV: &str = "RIMZ_MESSAGE_QUEUED_NOTICE_IDLE_MS";
pub(crate) const QUEUED_NOTICE_BUSY_DELAY: Duration = Duration::from_secs(20 * 60);
pub(crate) const QUEUED_NOTICE_BUSY_ENV: &str = "RIMZ_MESSAGE_QUEUED_NOTICE_BUSY_MS";
const DEFAULT_COMMAND_DELIVERY_WINDOW: Duration = Duration::from_secs(180);
const COMMAND_DELIVERY_WINDOW_ENV: &str = "RIMZ_MESSAGE_COMMAND_DELIVERY_WINDOW_MS";
pub(crate) const DEFAULT_COMMAND_VALIDITY: Duration = Duration::from_secs(600);
const COMMAND_VALIDITY_ENV: &str = "RIMZ_MESSAGE_COMMAND_VALIDITY_MS";
pub const MAX_DELIVERY_ATTEMPTS: u32 = 5;
pub(super) const CLAIM_TTL: Duration = Duration::from_secs(15);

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
    TeamReport,
    SubagentRestarted,
    SubagentStalled,
    TeamStalled,
    StallInterrupt,
    MessageUndelivered,
    MessageQueued,
    WorkflowReport,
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
    fn section_origin(&self) -> SectionOrigin {
        match self {
            Self::Human => SectionOrigin::Human,
            Self::Agent { .. } => SectionOrigin::Agent(self.render()),
            Self::Subagent { .. } => SectionOrigin::Subagent(self.render()),
            Self::Harness { notice } => notice.section_origin(self.render()),
            Self::System => SectionOrigin::Harness,
        }
    }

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoCompact {
    Percent(u8),
    Tokens(u64),
}

impl AutoCompact {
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

    pub(crate) fn parse_native_window(raw: &str) -> Result<u64, String> {
        match Self::parse(raw)? {
            Self::Tokens(tokens) if (100_000..=1_000_000).contains(&tokens) => Ok(tokens),
            _ => Err("auto-compact must be a token count from 100k through 1M".to_owned()),
        }
    }

    pub(crate) fn reached(self, occupied: u64, window: Option<u64>) -> bool {
        match self {
            Self::Percent(percent) => window.is_some_and(|window| {
                window > 0 && u128::from(occupied) * 100 >= u128::from(window) * u128::from(percent)
            }),
            Self::Tokens(tokens) => occupied >= tokens,
        }
    }

    pub(crate) fn triggered(self, agent: &AgentState) -> bool {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    pub address: String,
    pub status: AgentStatus,
    pub dwell_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub met_at: Option<Timestamp>,
}

impl AfterCondition {
    pub(crate) fn card_ref(&self) -> AgentCardRef<'_> {
        AgentCardRef::new(&self.kind, &self.agent_id, self.agent_name.as_deref())
            .with_launch(self.launch_id.as_ref())
    }

    pub(in crate::store) fn expiry_reason(&self) -> String {
        format!(
            "watched agent {} ended before it finished its queued work",
            self.address
        )
    }
}

impl WhenCondition {
    pub(crate) fn card_ref(&self) -> AgentCardRef<'_> {
        AgentCardRef::new(&self.kind, &self.agent_id, self.agent_name.as_deref())
            .with_launch(self.launch_id.as_ref())
    }

    pub(crate) fn expiry_reason(&self) -> String {
        format!(
            "watched agent {} ended before '{} {}' was met",
            self.address,
            self.status.as_str(),
            format_dwell(self.dwell_secs)
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "premise")]
pub enum Premise {
    Lifespan {
        until: Timestamp,
    },
    NotPromptedSince {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_prompt_at: Option<Timestamp>,
    },
    StageVisit {
        checkout: std::path::PathBuf,
        stage: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at: Option<Timestamp>,
    },
    ProviderPark {
        parked_since: Timestamp,
    },
    StillQueued {
        message_id: MessageId,
    },
    OverHandOffLimit {
        threshold: u64,
    },
    OverCeiling {
        threshold: u64,
    },
    StillStalled {
        quiet_since: Timestamp,
    },
    #[serde(untagged)]
    Other(serde_json::Value),
}

impl Premise {
    pub const NONE: Vec<Self> = Vec::new();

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub in_reply_to: Vec<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about_run: Option<RunId>,
    pub workspace_id: WorkspaceId,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_epoch: Option<u32>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reply_wanted: bool,
    #[serde(default)]
    pub body: MessageBody,
    pub text: String,
    #[serde(default)]
    pub enter: RetiredEnter,
    pub gate: DeliveryGate,
    #[serde(default)]
    pub force: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    pub status: MessageStatus,
    pub enqueued_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub register_by: Option<Timestamp>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub unconfirmed_sends: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sent_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<AfterCondition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub when: Vec<WhenCondition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing_hold: Option<TypingHold>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forced_keepalive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_notice_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announced_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<AutoCompact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_compact: Option<SoftCompactStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows_command: Option<MessageId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub past_stop: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub premises: Vec<Premise>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub team_return: Vec<ReturningMember>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub on_argv: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub key_pressed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturningMember {
    pub launch_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub epoch: u32,
}

fn is_zero(epoch: &u32) -> bool {
    *epoch == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoftCompactStep {
    WrapUp,
    Continue,
}

impl MessageRecord {
    pub(in crate::store) fn wants_undelivered_notice(&self) -> bool {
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

    pub(crate) fn in_flight(&self) -> bool {
        self.status == MessageStatus::Sent || self.awaiting_late_ack()
    }

    pub fn is_user_input(&self) -> bool {
        matches!(self.sender, MessageSender::Human)
            && !self.automated
            && self.gate != DeliveryGate::Resume
    }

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

    #[must_use]
    pub(crate) fn with_in_reply_to(mut self, in_reply_to: Vec<MessageId>) -> Self {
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

    #[must_use]
    pub(crate) fn with_auto_compact(mut self, auto_compact: Option<AutoCompact>) -> Self {
        self.auto_compact = auto_compact;
        self
    }

    #[must_use]
    pub fn with_body(mut self, body: MessageBody) -> Self {
        self.body = body;
        self
    }

    #[must_use]
    pub(crate) fn with_force(mut self, force: bool) -> Self {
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

    #[must_use]
    pub fn with_sender(mut self, sender: MessageSender) -> Self {
        self.sender = sender;
        self
    }

    pub fn card_ref(&self) -> AgentCardRef<'_> {
        AgentCardRef::new(&self.kind, &self.agent_id, self.agent_name.as_deref())
            .with_launch(self.launch_id.as_ref())
    }

    pub(crate) fn same_card(&self, card: AgentCardRef<'_>) -> bool {
        self.card_ref().matches(card)
    }

    pub fn same_agent_card(&self, agent: &AgentState) -> bool {
        self.same_card(agent.card_ref())
    }

    pub(crate) fn announces_to(&self, card: &AgentState, now: Timestamp) -> bool {
        self.sender.is_conversation()
            && self.body == MessageBody::Prompt
            && self.status == MessageStatus::Queued
            && self.is_deliverable(now)
            && self.same_agent_card(card)
    }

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

    pub(crate) fn awaits_resumed_provider(&self) -> bool {
        self.register_by.is_some() || self.body == MessageBody::Command
    }

    pub(in crate::store) fn receiver_address(&self) -> String {
        self.address.clone().unwrap_or_else(|| {
            format!(
                "@{}",
                self.agent_name.as_deref().unwrap_or(self.agent_id.as_str())
            )
        })
    }

    pub(in crate::store) fn failed_resume_reason(&self, kind: &str, what: &str) -> String {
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
                    .and_then(ContextFill::tokens)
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

    pub(crate) fn retire_premises_at_key(&mut self) -> bool {
        let before = self.premises.len();
        self.premises.retain(|premise| !premise.ends_at_key());
        self.premises.len() != before
    }

    fn is_owed_continue_of(&self, row: &AgentState) -> bool {
        row.soft_compact_in_flight()
            && row
                .soft_compact
                .as_ref()
                .and_then(|mark| mark.continue_owed.as_ref())
                .is_some_and(|owed| owed.message_id == self.message_id)
    }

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
        let over = row
            .context_fill()
            .and_then(ContextFill::tokens)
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

    pub(crate) fn carries_premise(&self) -> bool {
        !self.premises.is_empty()
            || self.idle_since.is_some()
            || self.about_run.is_some()
            || self.soft_compact == Some(SoftCompactStep::Continue)
            || self.body == MessageBody::Command
            || matches!(&self.sender, MessageSender::Harness { notice } if notice.awaits_join())
    }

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

    pub(crate) fn is_ready(&self, now: Timestamp) -> bool {
        self.not_before.is_none_or(|not_before| not_before <= now)
    }

    pub(crate) fn conditions_met(&self) -> bool {
        self.after
            .iter()
            .all(|condition| condition.met_at.is_some())
            && self.when.iter().all(|condition| condition.met_at.is_some())
    }

    pub(crate) fn is_deliverable(&self, now: Timestamp) -> bool {
        self.soft_compact != Some(SoftCompactStep::WrapUp)
            && self.is_ready(now)
            && self.conditions_met()
            && !self.expired(now)
            && !self.lifespan_over(now)
    }

    pub(crate) fn is_open_and_due(&self, now: Timestamp) -> bool {
        self.status.is_open() && self.is_deliverable(now)
    }

    fn perishable(&self) -> bool {
        self.body == MessageBody::Command && self.automated && self.hand_off_threshold().is_none()
    }

    pub fn expires_at(&self) -> Option<Timestamp> {
        self.perishable()
            .then(|| self.enqueued_at + command_validity())
    }

    pub(crate) fn expired(&self, now: Timestamp) -> bool {
        self.status == MessageStatus::Queued && self.expires_at().is_some_and(|at| now >= at)
    }

    pub fn sent_reconcile_deadline(&self) -> Option<Timestamp> {
        (self.status == MessageStatus::Sent).then(|| {
            self.retry_after.unwrap_or_else(|| {
                self.last_sent_at.unwrap_or(self.updated_at) + self.body.delivery_window()
            })
        })
    }

    pub(crate) fn sent_hold_expired(&self, now: Timestamp) -> bool {
        self.sent_reconcile_deadline()
            .is_some_and(|deadline| now >= deadline)
    }

    pub(crate) fn held_by_compaction(&self, agent: &AgentState) -> bool {
        self.status == MessageStatus::Sent
            && agent.compacting_since.is_some()
            && self.same_agent_card(agent)
    }

    pub(crate) fn awaiting_late_ack(&self) -> bool {
        self.status == MessageStatus::Queued
            && self.unconfirmed_sends > 0
            && self.last_sent_at.is_some()
    }

    fn independent_queued_deadlines(&self, now: Timestamp) -> impl Iterator<Item = Timestamp> {
        self.expires_at()
            .into_iter()
            .chain(self.lifespan_until())
            .chain(self.register_by.filter(|deadline| *deadline > now))
    }

    pub(in crate::store) fn wake_deadline(&self, now: Timestamp) -> Option<Timestamp> {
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
                    self.independent_queued_deadlines(now)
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

    fn batchable(&self) -> bool {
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

    pub(in crate::store) fn resends_unconfirmed(&self) -> bool {
        self.body == MessageBody::Prompt
            && !matches!(
                self.sender,
                MessageSender::Harness {
                    notice: HarnessNotice::StallInterrupt
                }
            )
    }
}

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

pub fn opens_slash_command(text: &str) -> bool {
    text.trim_start().starts_with('/')
}

pub(crate) fn idle_compaction_edge(agent: &AgentState) -> Option<Timestamp> {
    agent.turn_started_at.max(agent.turn_ended_at)
}

pub(crate) fn gate_open(gate: DeliveryGate, status: AgentStatus) -> bool {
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
                message.independent_queued_deadlines(now).min()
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

fn in_flight_claim<'a>(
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

pub(crate) fn older_ready_blocker<'a>(
    pending: impl IntoIterator<Item = &'a MessageRecord>,
    candidate: &MessageRecord,
    now: Timestamp,
) -> Option<&'a MessageRecord> {
    pending
        .into_iter()
        .filter(|message| {
            holds_boundary(message, now)
                && message.same_card(candidate.card_ref())
                && same_delivery_lane(candidate.gate, message.gate)
                && ahead_in_fifo(message, candidate)
                && (message.status == MessageStatus::Sent || message.is_deliverable(now))
        })
        .min_by_key(|message| queue_order_key(message))
}

fn ahead_in_fifo(other: &MessageRecord, candidate: &MessageRecord) -> bool {
    if other.message_id == candidate.message_id {
        return false;
    }
    queue_order_key(other) < queue_order_key(candidate)
        || (other.status != MessageStatus::Queued
            && other.message_id.as_str() < candidate.message_id.as_str())
}

fn same_delivery_lane(candidate: DeliveryGate, queued: DeliveryGate) -> bool {
    match candidate {
        DeliveryGate::Resume => queued == DeliveryGate::Resume,
        DeliveryGate::Done | DeliveryGate::Any => queued != DeliveryGate::Resume,
    }
}

pub(in crate::store) fn delivery_batch_indices(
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
        || older_ready_blocker(live, head, now).is_some()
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

pub(in crate::store) fn claim_expired(last_attempt_at: Option<Timestamp>, now: Timestamp) -> bool {
    let Some(last) = last_attempt_at else {
        return true;
    };
    let age = now.duration_since(last);
    age.is_negative() || (age.as_secs() as u64) >= CLAIM_TTL.as_secs()
}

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

pub(crate) const REPLY_WANTED_MARK: &str = ", wants a reply";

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

pub(in crate::store) fn prompt_is_harness_delivered(prompt: &str) -> bool {
    if prompt.trim().is_empty() {
        return false;
    }
    classify_submitted_prompt_with_pool(prompt, &[], &mut Vec::new())
        .into_iter()
        .all(|section| section.origin != SectionOrigin::Human)
}

fn all_sections_match(prompt: &str, matches: impl Fn(HeaderKind) -> bool) -> bool {
    !prompt.trim().is_empty()
        && split_batched_prompt(prompt)
            .into_iter()
            .filter(|section| !section.trim().is_empty())
            .all(|section| {
                parse_message_header(section.trim_start()).is_some_and(|(kind, ..)| matches(kind))
            })
}

pub fn prompt_is_keepalive_only(prompt: &str) -> bool {
    all_sections_match(prompt, |kind| {
        kind == HeaderKind::Notice(HarnessNotice::CacheKeepalive)
    })
}

pub(super) fn transition_mode(observation: &AgentLifecycleObservation) -> TransitionMode {
    let prompt = observation.prompt.as_deref();
    match (observation.is_state_snapshot(), prompt) {
        (true, _) => TransitionMode::Snapshot,
        (false, Some(prompt)) if prompt_is_keepalive_only(prompt) => TransitionMode::KeepaliveEdge,
        _ => TransitionMode::Edge,
    }
}

pub(in crate::store) fn prompt_is_wake_only(prompt: &str) -> bool {
    all_sections_match(prompt, |kind| {
        matches!(
            kind,
            HeaderKind::Notice(HarnessNotice::Wait | HarnessNotice::Signal)
        )
    })
}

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

pub(crate) struct PromptSection<'a> {
    pub(crate) text: String,
    pub(crate) origin: SectionOrigin,
    pub(crate) record: Option<&'a MessageRecord>,
}

pub(crate) fn human_opened_turn(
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

#[cfg(test)]
pub(crate) fn classify_submitted_prompt<'a>(
    prompt: &str,
    delivered: &[&'a MessageRecord],
    in_flight: &[&'a MessageRecord],
) -> Vec<PromptSection<'a>> {
    let mut unmatched = in_flight.to_vec();
    classify_submitted_prompt_with_pool(prompt, delivered, &mut unmatched)
}

pub(crate) fn classify_submitted_prompt_with_pool<'a>(
    prompt: &str,
    delivered: &[&'a MessageRecord],
    unmatched: &mut Vec<&'a MessageRecord>,
) -> Vec<PromptSection<'a>> {
    let delivered = paste_order(delivered.iter().copied());
    let aligned = align_paste_ordered(prompt, &delivered);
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

pub(crate) fn paste_order<'a>(
    batch: impl IntoIterator<Item = &'a MessageRecord>,
) -> Vec<&'a MessageRecord> {
    let (user, rest): (Vec<_>, Vec<_>) = batch
        .into_iter()
        .partition(|record| record.sender == MessageSender::Human);
    user.into_iter().chain(rest).collect()
}

fn header_prefix(sender: &MessageSender) -> Option<String> {
    match sender {
        MessageSender::Agent { .. } => Some("Type: AGENT_MESSAGE\nFrom: @".to_owned()),
        MessageSender::Subagent { .. } => Some("Type: SUBAGENT_REPORT\nFrom: @".to_owned()),
        MessageSender::Harness { notice } => Some(format!(
            "Type: {}\nFrom: @rimz\nContent:\n",
            notice.header_type()
        )),
        MessageSender::Human | MessageSender::System => None,
    }
}

pub(crate) fn align_submitted_prompt<'a>(
    prompt: &'a str,
    records: &[&MessageRecord],
) -> Option<(Option<&'a str>, Vec<&'a str>, Option<&'a str>)> {
    let records = paste_order(records.iter().copied());
    align_paste_ordered(prompt, &records)
}

fn align_paste_ordered<'a>(
    prompt: &'a str,
    records: &[&MessageRecord],
) -> Option<(Option<&'a str>, Vec<&'a str>, Option<&'a str>)> {
    let first = records.first()?;
    let prompt = prompt.trim();
    if first.sender == MessageSender::System {
        let (segments, trailing) = align_submitted_prompt_from(prompt, records)?;
        return trailing.is_empty().then_some((None, segments, None));
    }
    let anchor = header_prefix(&first.sender).unwrap_or_else(|| first.text.trim().to_owned());
    if anchor.is_empty() {
        return None;
    }
    for (start, _) in prompt.match_indices(&anchor) {
        if first.sender == MessageSender::Human && header_line_before(prompt, start) {
            break;
        }
        let Some((segments, trailing)) = align_submitted_prompt_from(&prompt[start..], records)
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
        if let Some(header) = header_prefix(&record.sender) {
            body = body.strip_prefix(&header)?;
            if !matches!(record.sender, MessageSender::Harness { .. }) {
                let (handle, text) = body.split_once("\nContent:\n")?;
                parse_sender_handle(handle)?;
                body = text;
            }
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
