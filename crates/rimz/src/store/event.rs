//! Event envelope appended to `events.log.jsonl`.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Value, json};

use crate::agents::{AgentLifecycleObservation, AgentState, LaunchParams, LifecycleSignal};
use crate::ids::{
    AgentKind, AgentSessionId, EventId, MessageId, MuxName, PaneId, RunId, WorkspaceId,
};
use crate::pane::RuntimeOwner;
use crate::store::message::{
    DeliveryGate, MessageBody, MessageRecord, MessageSender, MessageStatus, SoftCompactStep,
};

// v2: `agent.lifecycle` params carry a `signal` (the agent-agnostic lifecycle
// intent folded through `agents::lifecycle::step`) in place of the legacy bare
// `status` + `compacting`; signal-less lifecycle frames fold to nothing.
pub const EVENT_SCHEMA_VERSION: &str = "rimz.event.v2";
pub const AGENT_LIFECYCLE_METHOD: &str = "agent.lifecycle";
pub const SIGNAL_METHOD: &str = "signal.emit";
pub const SOFT_COMPACT_CLAIMED_METHOD: &str = "agent.soft_compact_claimed";

macro_rules! lifetime_fields {
    ($transcript:ident; $($observation:ident),*; $($launch:ident),*) => {
        pub(super) fn observation_for_event(obs: &AgentLifecycleObservation) -> AgentLifecycleObservation {
            let mut projected = obs.clone();
            if obs.signal.establishes_identity() || obs.parent_agent_id.is_some() {
                return projected;
            }
            if !matches!(
                obs.signal,
                LifecycleSignal::TurnEnded { .. }
                    | LifecycleSignal::TurnInterrupted { .. }
                    | LifecycleSignal::Ended
            ) {
                projected.$transcript = None;
            }
            $(projected.$observation = None;)*
            $(projected.launch.$launch = Default::default();)*
            projected
        }

        pub(super) fn carry_lifetime_fields(state: &mut AgentState, prior: &AgentState) {
            state.$transcript.clone_from(&prior.$transcript);
            state.worktree_path.clone_from(&prior.worktree_path);
            state.worktree_branch.clone_from(&prior.worktree_branch);
            state.worktree_branches.clone_from(&prior.worktree_branches);
            $(state.$observation.clone_from(&prior.$observation);)*
            $(state.$launch.clone_from(&prior.$launch);)*
        }
    };
}

lifetime_fields!(
    transcript_path; account_key;
    role, team, loop_task, loop_booked_by, loop_on, loop_fire, report_to, automation, channel, lane, profile, login,
    tier, middleware, labels, record, checkout, add_dirs, untrusted_checkout
);

pub(crate) const MAX_SIGNAL_NAME_BYTES: usize = 64;

const RESERVED_FAMILIES: &[&str] = &[
    "agent", "shell", "watch", "wait", "team", "ci", "pr", "trunk", "worktree", "workflow",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitSignal {
    TrunkMoved,
}

impl GitSignal {
    pub const ALL: &[Self] = &[Self::TrunkMoved];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TrunkMoved => "trunk.moved",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SignalName(String);

impl SignalName {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn family(&self) -> &str {
        self.0.split('.').next().unwrap_or(&self.0)
    }

    pub fn is_reserved(&self) -> bool {
        RESERVED_FAMILIES.contains(&self.family())
    }
}

impl fmt::Display for SignalName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for SignalName {
    type Err = SignalNameErr;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let valid = !raw.is_empty()
            && raw.len() <= MAX_SIGNAL_NAME_BYTES
            && raw.split('.').all(|segment| {
                !segment.is_empty()
                    && segment
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
                    && segment.chars().all(|ch| {
                        ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' || ch == '_'
                    })
            });
        valid
            .then(|| Self(raw.to_owned()))
            .ok_or_else(|| SignalNameErr(raw.to_owned()))
    }
}

impl Serialize for SignalName {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SignalName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid signal name `{0}`; use lowercase dot-separated words, at most 64 bytes")]
pub struct SignalNameErr(pub(crate) String);

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SignalSource {
    Cli,
    Watch,
    Lifecycle,
    Forge,
    Git,
    Worktree,
    Team,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentLifecyclePayload {
    #[serde(default)]
    pub event_name: Option<String>,
    #[serde(flatten)]
    pub observation: AgentLifecycleObservation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) replay: Option<HookLifecycleReplay>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct HookLifecycleReplay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_status: Option<crate::agents::AgentStatus>,
    pub status: crate::agents::AgentStatus,
    pub phase: crate::agents::lifecycle::TurnPhase,
    pub transition: crate::agents::LifecycleTransition,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compaction_closed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting_cleared: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_ask_id: Option<crate::ids::AskId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opened_turn: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ping: Option<crate::agents::lifecycle::PingEdge>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalEventPayload {
    pub name: SignalName,
    #[serde(default)]
    pub payload: serde_json::Map<String, Value>,
    pub source: SignalSource,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentLaunchState {
    #[default]
    Starting,
    Bound,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentLaunchPayload {
    pub agent_id: AgentSessionId,
    /// Stable RimZ identity exported to the launched process. The rollup keeps
    /// it when the provisional `agent_id` is replaced by a provider session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    /// Lowercase SHA-256 of configured system-prompt inputs at fresh launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_digest: Option<String>,
    pub agent_name: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent_name_explicit: bool,
    #[serde(flatten)]
    pub launch: LaunchParams,
    #[serde(default)]
    pub state: AgentLaunchState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_owner: Option<RuntimeOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentAttachPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<crate::agents::LaunchRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<crate::agents::TierStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub middleware: Option<crate::agents::MiddlewareStamp>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub labels: BTreeSet<String>,
    /// The requested permission mode after the kind's mapping, not the provider's granted mode.
    /// `None` means unknown: a legacy launch, a kind without a default, or raw permission flags.
    #[serde(flatten, with = "crate::agents::definition::durable_opt_mode")]
    pub mode: Option<crate::agents::PermissionMode>,
    pub agent_id: AgentSessionId,
    /// The recorded launch override, not the profile default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::config::Isolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_isolation: Option<crate::config::Isolation>,
    /// Stable identity exported by the resume wrapper. Older attach events and
    /// wrappers that predate launch identity leave this unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    /// The swap epoch the attaching wrapper runs under. An attach below the
    /// row's epoch is stale and folds to nothing; older events leave it unset
    /// and keep the row's epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u32>,
    /// The account this launch runs under, `default` spelled out. Events
    /// written before the field leave it unset, and the stamp stays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<crate::ids::LoginName>,
    pub pane_id: PaneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_pid: Option<u32>,
    pub runtime_owner: RuntimeOwner,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentLaunchWarningsPayload {
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTunePayload {
    pub agent_id: AgentSessionId,
    pub setting: crate::agents::state::TuneSetting,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// A smart-compaction reminder rung for one row: what the host pass arms in the pending file,
/// what the root hook-context hook that claims it carries on its ingress frame, and the params of
/// the `agent.soft_compact_claimed` event the apply side appends. The fold reads `agent_id`,
/// `compactions`, and `rung`; the rest feeds the assist record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoftCompactClaim {
    pub agent_id: AgentSessionId,
    /// The row's compaction epoch (`AgentState::compaction_count`) the rung was due in.
    pub compactions: u32,
    /// 1 at the smart-compact line, 2 at the second line 10% past it.
    pub rung: u8,
    pub threshold: crate::store::message::AutoCompact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupied_tokens: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionDeathCause {
    Crash,
    Reboot,
}

impl SessionDeathCause {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Crash => "crash",
            Self::Reboot => "reboot",
        }
    }
}

impl std::fmt::Display for SessionDeathCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDeathAgent {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDeathPayload {
    pub cause: SessionDeathCause,
    pub lost_agents: Vec<SessionDeathAgent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastDeathMarker {
    pub cause: SessionDeathCause,
    pub lost_agents: Vec<SessionDeathAgent>,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageEventMethod {
    Queued,
    Edited,
    AfterMet,
    WhenMet,
    Sent,
    Delivered,
    TimedOut,
    Errored,
    Canceled,
    Abandoned,
    Expired,
    Archived,
}

impl MessageEventMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "message.queued",
            Self::Edited => "message.edited",
            Self::AfterMet => "message.after_met",
            Self::WhenMet => "message.when_met",
            Self::Sent => "message.sent",
            Self::Delivered => "message.delivered",
            Self::TimedOut => "message.timed_out",
            Self::Errored => "message.errored",
            Self::Canceled => "message.canceled",
            Self::Abandoned => "message.abandoned",
            Self::Expired => "message.expired",
            Self::Archived => "message.archived",
        }
    }

    pub const fn for_terminal_status(status: MessageStatus) -> Option<Self> {
        match status {
            MessageStatus::Queued => None,
            MessageStatus::Claimed => None,
            MessageStatus::Sent => None,
            MessageStatus::Delivered => Some(Self::Delivered),
            MessageStatus::TimedOut => Some(Self::TimedOut),
            MessageStatus::Errored => Some(Self::Errored),
            MessageStatus::Canceled => Some(Self::Canceled),
            MessageStatus::Abandoned => Some(Self::Abandoned),
            MessageStatus::Expired => Some(Self::Expired),
            MessageStatus::Archived => Some(Self::Archived),
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "message.queued" => Some(Self::Queued),
            "message.edited" => Some(Self::Edited),
            "message.after_met" => Some(Self::AfterMet),
            "message.when_met" => Some(Self::WhenMet),
            "message.sent" => Some(Self::Sent),
            "message.delivered" => Some(Self::Delivered),
            "message.timed_out" => Some(Self::TimedOut),
            "message.errored" => Some(Self::Errored),
            "message.canceled" | "message.removed" => Some(Self::Canceled),
            "message.abandoned" => Some(Self::Abandoned),
            "message.expired" => Some(Self::Expired),
            "message.archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageEventPayload {
    pub message_id: MessageId,
    /// Receiver handle as resolved at enqueue for terminal rows. Terminal
    /// bounces carry the raw unresolved target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::ids::lenient_lane_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel: Option<crate::ids::LaneName>,
    pub gate: DeliveryGate,
    pub status: MessageStatus,
    #[serde(default)]
    pub body: MessageBody,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    pub forced: bool,
    pub text_len: usize,
    #[serde(default)]
    pub enter: crate::store::message::RetiredEnter,
    pub attempts: u32,
    #[serde(default)]
    pub unconfirmed_sends: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<MessageSender>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueued_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_compact: Option<SoftCompactStep>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub past_stop: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub key_pressed: bool,
}

impl MessageEventPayload {
    pub fn from_record(message: &MessageRecord, reason: Option<&str>) -> Self {
        Self {
            message_id: message.message_id.clone(),
            address: message.address.clone(),
            kind: message.kind.clone(),
            agent_id: message.agent_id.clone(),
            agent_name: message.agent_name.clone(),
            channel: message.channel.clone(),
            gate: message.gate,
            status: message.status,
            body: message.body,
            pane_id: message.pane_id.clone(),
            forced: message.force,
            text_len: message.text.len(),
            enter: message.enter,
            attempts: message.attempts,
            unconfirmed_sends: message.unconfirmed_sends,
            sender: attributed_sender(&message.sender),
            reason: reason.map(ToOwned::to_owned),
            enqueued_at: Some(message.enqueued_at),
            delivered_at: message.delivered_at,
            compacted_context_tokens: message.compacted_context_tokens,
            soft_compact: message.soft_compact,
            past_stop: message.past_stop,
            key_pressed: message.key_pressed,
        }
    }

    pub fn unresolved(
        message_id: MessageId,
        address: String,
        channel: Option<crate::ids::LaneName>,
        sender: MessageSender,
        text_len: usize,
        reason: String,
        at: Timestamp,
    ) -> Self {
        Self {
            agent_id: AgentSessionId::from(format!("unresolved_{}", message_id.as_str())),
            message_id,
            address: Some(address),
            kind: AgentKind::new_unchecked("unknown"),
            agent_name: None,
            channel,
            gate: DeliveryGate::Done,
            status: MessageStatus::Errored,
            body: MessageBody::Prompt,
            pane_id: None,
            forced: false,
            text_len,
            enter: crate::store::message::RetiredEnter,
            attempts: 0,
            unconfirmed_sends: 0,
            sender: attributed_sender(&sender),
            reason: Some(reason),
            enqueued_at: Some(at),
            delivered_at: None,
            compacted_context_tokens: None,
            soft_compact: None,
            past_stop: false,
            key_pressed: false,
        }
    }
}

fn attributed_sender(sender: &MessageSender) -> Option<MessageSender> {
    match sender {
        MessageSender::Human => None,
        MessageSender::Agent { .. }
        | MessageSender::Harness { .. }
        | MessageSender::Subagent { .. }
        | MessageSender::System => Some(sender.clone()),
    }
}

impl AgentLifecyclePayload {
    pub fn new(event_name: impl Into<String>, observation: &AgentLifecycleObservation) -> Self {
        Self {
            event_name: Some(event_name.into()),
            observation: observation.clone(),
            replay: None,
        }
    }
}

#[derive(Clone, Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "the optional digest adds one String slot; keep launch payloads inline without another allocation or a public variant change"
)]
pub enum EventKind<'a> {
    AgentLifecycle(Box<AgentLifecyclePayload>),
    Signal(SignalEventPayload),
    AgentAttach(AgentAttachPayload),
    AgentLaunchWarnings(AgentLaunchWarningsPayload),
    AgentTune(AgentTunePayload),
    AgentSoftCompactClaimed(SoftCompactClaim),
    AgentLaunch(AgentLaunchPayload),
    Message {
        method: MessageEventMethod,
        payload: MessageEventPayload,
    },
    SessionRebirth,
    SessionDeath(SessionDeathPayload),
    /// Deliberate carrier for audit/user events that have not graduated to a
    /// folded typed variant yet, including old `feed.*`/`event.emit` frames and
    /// unknown methods from older or newer binaries.
    Other {
        method: &'a str,
        params: &'a RawValue,
    },
}

impl PartialEq for EventKind<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::AgentLifecycle(left), Self::AgentLifecycle(right)) => left == right,
            (Self::Signal(left), Self::Signal(right)) => left == right,
            (Self::AgentAttach(left), Self::AgentAttach(right)) => left == right,
            (Self::AgentLaunchWarnings(left), Self::AgentLaunchWarnings(right)) => left == right,
            (Self::AgentTune(left), Self::AgentTune(right)) => left == right,
            (Self::AgentSoftCompactClaimed(left), Self::AgentSoftCompactClaimed(right)) => {
                left == right
            }
            (Self::AgentLaunch(left), Self::AgentLaunch(right)) => left == right,
            (
                Self::Message {
                    method: left_method,
                    payload: left_payload,
                },
                Self::Message {
                    method: right_method,
                    payload: right_payload,
                },
            ) => left_method == right_method && left_payload == right_payload,
            (Self::SessionRebirth, Self::SessionRebirth) => true,
            (Self::SessionDeath(left), Self::SessionDeath(right)) => left == right,
            (
                Self::Other {
                    method: left_method,
                    params: left_params,
                },
                Self::Other {
                    method: right_method,
                    params: right_params,
                },
            ) => left_method == right_method && left_params.get() == right_params.get(),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub schema_version: String,
    pub event_id: EventId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingress: Option<EventId>,
    pub workspace_id: WorkspaceId,
    pub session_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mux: Option<MuxName>,
    pub source: String,
    pub source_kind: String,
    pub method: String,
    pub timestamp: Timestamp,
    pub params: Box<RawValue>,
}

impl PartialEq for EventEnvelope {
    fn eq(&self, other: &Self) -> bool {
        self.schema_version == other.schema_version
            && self.event_id == other.event_id
            && self.ingress == other.ingress
            && self.workspace_id == other.workspace_id
            && self.session_name == other.session_name
            && self.mux == other.mux
            && self.source == other.source
            && self.source_kind == other.source_kind
            && self.method == other.method
            && self.timestamp == other.timestamp
            && self.params.get() == other.params.get()
    }
}

impl EventEnvelope {
    pub fn new(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        source: impl Into<String>,
        source_kind: impl Into<String>,
        method: impl Into<String>,
        params: Value,
    ) -> Self {
        Self {
            schema_version: EVENT_SCHEMA_VERSION.to_owned(),
            event_id: EventId::new(),
            ingress: None,
            workspace_id,
            session_name: session_name.into(),
            mux: None,
            source: source.into(),
            source_kind: source_kind.into(),
            method: method.into(),
            timestamp: Timestamp::now(),
            params: to_raw_value(&params).expect("params is valid JSON"),
        }
    }

    /// Decode raw params into an untyped value for test assertions.
    /// Production readers use [`kind`](Self::kind) to parse the typed event they need.
    #[cfg(any(test, feature = "testkit"))]
    pub fn params_value(&self) -> Value {
        serde_json::from_str(self.params.get()).expect("RawValue guarantees params JSON is valid")
    }

    /// Constructor for the `session.rebirth` boundary a genuine mux-session
    /// birth appends. A reborn session renumbers panes from zero, so every
    /// pane stamp recorded before this instant names a pane that no longer
    /// exists — the agent rollup fold clears them all at this point in the
    /// log ([`crate::store::snapshot`]'s reducer), keeping a prior
    /// incarnation's session off a reused pane id. The sessions themselves
    /// stay: the boundary unstamps, it never ends a session.
    pub fn session_rebirth(workspace_id: WorkspaceId, session_name: impl Into<String>) -> Self {
        Self::new(
            workspace_id,
            session_name,
            "rimz",
            "runtime",
            "session.rebirth",
            json!({}),
        )
    }

    /// Constructor for the `session.death` audit marker written before a
    /// genuine mux-session birth when the previous incarnation died by reboot
    /// or mux crash.
    pub fn session_death(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        cause: SessionDeathCause,
        lost_agents: Vec<SessionDeathAgent>,
    ) -> Self {
        let params = serde_json::to_value(SessionDeathPayload { cause, lost_agents })
            .expect("SessionDeathPayload contains only JSON-serializable fields");
        Self::new(
            workspace_id,
            session_name,
            "rimz",
            "runtime",
            "session.death",
            params,
        )
    }

    pub fn agent_launched(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        kind: &AgentKind,
        payload: AgentLaunchPayload,
    ) -> Self {
        let params = serde_json::to_value(&payload)
            .expect("AgentLaunchPayload contains only JSON-serializable fields");
        Self::new(
            workspace_id,
            session_name,
            kind.as_str(),
            "agent",
            "agent.launched",
            params,
        )
    }

    pub fn agent_attached(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        kind: &AgentKind,
        payload: AgentAttachPayload,
    ) -> Self {
        let params = serde_json::to_value(&payload)
            .expect("AgentAttachPayload contains only JSON-serializable fields");
        Self::new(
            workspace_id,
            session_name,
            kind.as_str(),
            "agent",
            "agent.attached",
            params,
        )
    }

    pub fn agent_launch_warnings(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        kind: &AgentKind,
        payload: AgentLaunchWarningsPayload,
    ) -> Self {
        let params = serde_json::to_value(&payload)
            .expect("AgentLaunchWarningsPayload contains only JSON-serializable fields");
        Self::new(
            workspace_id,
            session_name,
            kind.as_str(),
            "agent",
            "agent.launch_warnings",
            params,
        )
    }

    pub fn agent_soft_compact_claimed(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        kind: &AgentKind,
        claim: &SoftCompactClaim,
    ) -> Self {
        let params = serde_json::to_value(claim)
            .expect("SoftCompactClaim contains only JSON-serializable fields");
        Self::new(
            workspace_id,
            session_name,
            kind.as_str(),
            "agent",
            SOFT_COMPACT_CLAIMED_METHOD,
            params,
        )
    }

    pub fn kind(&self) -> EventKind<'_> {
        match self.method.as_str() {
            AGENT_LIFECYCLE_METHOD => {
                serde_json::from_str::<AgentLifecyclePayload>(self.params.get())
                    .ok()
                    .map(Box::new)
                    .map(EventKind::AgentLifecycle)
                    .unwrap_or(EventKind::Other {
                        method: self.method.as_str(),
                        params: &self.params,
                    })
            }
            SIGNAL_METHOD => serde_json::from_str(self.params.get())
                .map(EventKind::Signal)
                .unwrap_or(EventKind::Other {
                    method: self.method.as_str(),
                    params: &self.params,
                }),
            "agent.launched" => serde_json::from_str(self.params.get())
                .map(EventKind::AgentLaunch)
                .unwrap_or(EventKind::Other {
                    method: self.method.as_str(),
                    params: &self.params,
                }),
            "agent.attached" => serde_json::from_str(self.params.get())
                .map(EventKind::AgentAttach)
                .unwrap_or(EventKind::Other {
                    method: self.method.as_str(),
                    params: &self.params,
                }),
            "agent.launch_warnings" => serde_json::from_str(self.params.get())
                .map(EventKind::AgentLaunchWarnings)
                .unwrap_or(EventKind::Other {
                    method: self.method.as_str(),
                    params: &self.params,
                }),
            "agent.tune" => serde_json::from_str(self.params.get())
                .map(EventKind::AgentTune)
                .unwrap_or(EventKind::Other {
                    method: self.method.as_str(),
                    params: &self.params,
                }),
            SOFT_COMPACT_CLAIMED_METHOD => serde_json::from_str(self.params.get())
                .map(EventKind::AgentSoftCompactClaimed)
                .unwrap_or(EventKind::Other {
                    method: self.method.as_str(),
                    params: &self.params,
                }),
            "session.rebirth" => EventKind::SessionRebirth,
            "session.death" => serde_json::from_str(self.params.get())
                .map(EventKind::SessionDeath)
                .unwrap_or(EventKind::Other {
                    method: self.method.as_str(),
                    params: &self.params,
                }),
            method => MessageEventMethod::parse(method)
                .and_then(|method| {
                    serde_json::from_str(self.params.get())
                        .ok()
                        .map(|payload| EventKind::Message { method, payload })
                })
                .unwrap_or(EventKind::Other {
                    method: self.method.as_str(),
                    params: &self.params,
                }),
        }
    }

    /// Convenience constructor for an `agent.lifecycle` event. Store lifecycle
    /// intent handling calls this after a hook observation, so the sidebar's
    /// agent rollup sees the status and enrichment update without each adapter
    /// touching the store.
    pub fn agent_lifecycle(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        agent_kind: impl Into<String>,
        event_name: impl Into<String>,
        observation: &AgentLifecycleObservation,
    ) -> Self {
        let agent_kind = agent_kind.into();
        let params = serde_json::to_value(AgentLifecyclePayload::new(event_name, observation))
            .expect("AgentLifecyclePayload contains only JSON-serializable fields");
        Self::new(
            workspace_id,
            session_name,
            agent_kind.clone(),
            "agent-hook",
            AGENT_LIFECYCLE_METHOD,
            params,
        )
    }

    pub fn message_event(
        message: &MessageRecord,
        session_name: impl Into<String>,
        method: MessageEventMethod,
        reason: Option<&str>,
    ) -> Self {
        let params = serde_json::to_value(MessageEventPayload::from_record(message, reason))
            .expect("MessageEventPayload contains only JSON-serializable fields");
        Self::new(
            message.workspace_id.clone(),
            session_name,
            "rimz",
            "cli",
            method.as_str(),
            params,
        )
    }

    pub fn unresolved_message_event(
        workspace_id: WorkspaceId,
        session_name: impl Into<String>,
        address: String,
        channel: Option<crate::ids::LaneName>,
        sender: MessageSender,
        text_len: usize,
        reason: String,
    ) -> Self {
        let message_id = MessageId::new();
        let at = Timestamp::now();
        let params = serde_json::to_value(MessageEventPayload::unresolved(
            message_id, address, channel, sender, text_len, reason, at,
        ))
        .expect("MessageEventPayload contains only JSON-serializable fields");
        Self::new(
            workspace_id,
            session_name,
            "rimz",
            "cli",
            MessageEventMethod::Errored.as_str(),
            params,
        )
    }
}

#[cfg(test)]
mod tests;
