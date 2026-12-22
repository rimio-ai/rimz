use serde::{Deserialize, Serialize};

use crate::agents::AgentStatus;
use crate::ids::AskId;

mod event;

pub use event::{
    CONDITION_CHECKPOINT, DELIVERY_CHECKPOINT, LIFECYCLE_EVENT_VERSION, LifecycleEvent,
    LifecycleTransition, SignalSet,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentOutcome {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEndReason {
    UserExit,
    Cleared,
    Logout,
    Shutdown,
    Deleted,
}

impl SessionEndReason {
    pub const fn closed_label(self) -> &'static str {
        match self {
            Self::UserExit => "exited",
            Self::Cleared => "cleared",
            Self::Logout => "signed out",
            Self::Shutdown => "shutdown",
            Self::Deleted => "deleted",
        }
    }

    pub(crate) const fn successor_label(self) -> Option<&'static str> {
        match self {
            Self::Cleared => Some("after clear"),
            Self::UserExit | Self::Logout | Self::Shutdown | Self::Deleted => None,
        }
    }
}

macro_rules! lifecycle_signal_kinds {
    ($($variant:ident => $label:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum LifecycleSignalKind {
            $($variant),+
        }

        impl LifecycleSignalKind {
            pub const ALL: [Self; lifecycle_signal_kinds!(@count $($variant),+)] = [
                $(Self::$variant),+
            ];

            pub const fn short_label(self) -> &'static str {
                match self {
                    $(Self::$variant => $label),+
                }
            }
        }
    };
    (@count $($variant:ident),+ $(,)?) => {
        <[()]>::len(&[$(lifecycle_signal_kinds!(@unit $variant)),+])
    };
    (@unit $variant:ident) => {
        ()
    };
}

lifecycle_signal_kinds! {
    Registered => "registered",
    TurnStarted => "turn_started",
    TurnEnded => "turn_ended",
    ToolUsed => "tool_used",
    AwaitingInput => "awaiting_input",
    SubagentStarted => "subagent_started",
    SubagentStopped => "subagent_stopped",
    Compacting => "compacting",
    CompactionEnded => "compaction_ended",
    Ended => "ended",
    Lost => "lost",
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    Permission,
    DiffReview,
    PlanApproval,
    Question,
}

impl AskKind {
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::DiffReview => "diff review",
            Self::PlanApproval => "plan approval",
            Self::Question => "question",
        }
    }
}

pub(super) mod durable_ask_kind {
    use super::AskKind;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Wire {
        kind: AskKind,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        diff_review: bool,
    }

    pub(in crate::agents) fn serialize<S: Serializer>(
        value: &AskKind,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let wire = match *value {
            AskKind::DiffReview => Wire {
                kind: AskKind::Permission,
                diff_review: true,
            },
            kind => Wire {
                kind,
                diff_review: false,
            },
        };
        wire.serialize(serializer)
    }

    pub(in crate::agents) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<AskKind, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        if wire.diff_review && matches!(wire.kind, AskKind::Permission | AskKind::DiffReview) {
            Ok(AskKind::DiffReview)
        } else {
            Ok(wire.kind)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "signal", rename_all = "snake_case")]
pub enum LifecycleSignal {
    Registered,
    TurnStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    TurnEnded {
        errored: bool,
        parked_on_background: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    TurnInterrupted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    SubagentStarted,
    SubagentStopped {
        #[serde(default)]
        errored: bool,
    },
    ToolUsed {
        #[serde(flatten)]
        effect: ToolEffect,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    AwaitingInput {
        #[serde(flatten, with = "durable_ask_kind")]
        kind: AskKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask_id: Option<AskId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        #[serde(default, skip_serializing_if = "is_zero_usize")]
        extra_questions: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        granted_mode: Option<crate::agents::PermissionMode>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_tool: Option<crate::agent_activity::ToolUse>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_excerpt: Option<String>,
    },
    AskResolved {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native_key: Option<String>,
    },
    Compacting,
    CompactionEnded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto: Option<bool>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        failed: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        echo: bool,
    },
    Ended,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(from = "ToolFlags", into = "ToolFlags")]
pub enum ToolEffect {
    Observed,
    Mutating,
    Editing,
}

#[derive(Serialize, Deserialize)]
struct ToolFlags {
    mutates: bool,
    #[serde(default)]
    edits: bool,
}

impl From<ToolFlags> for ToolEffect {
    fn from(flags: ToolFlags) -> Self {
        match (flags.mutates, flags.edits) {
            (_, true) => Self::Editing,
            (true, false) => Self::Mutating,
            (false, false) => Self::Observed,
        }
    }
}

impl From<ToolEffect> for ToolFlags {
    fn from(effect: ToolEffect) -> Self {
        Self {
            mutates: effect != ToolEffect::Observed,
            edits: effect == ToolEffect::Editing,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalDisposition {
    Completed,
    Failed,
    Canceled,
}

fn is_zero_usize(n: &usize) -> bool {
    *n == 0
}

impl LifecycleSignal {
    pub fn terminal_disposition(&self) -> Option<TerminalDisposition> {
        match self {
            LifecycleSignal::TurnEnded {
                errored,
                parked_on_background,
                ..
            } if !parked_on_background => Some(if *errored {
                TerminalDisposition::Failed
            } else {
                TerminalDisposition::Completed
            }),
            LifecycleSignal::TurnInterrupted { .. } => Some(TerminalDisposition::Canceled),
            LifecycleSignal::Ended => Some(TerminalDisposition::Failed),
            _ => None,
        }
    }

    pub(crate) const fn clears_request_retry(&self) -> bool {
        matches!(
            self,
            Self::TurnStarted { .. }
                | Self::ToolUsed { .. }
                | Self::AwaitingInput { .. }
                | Self::TurnEnded { .. }
                | Self::TurnInterrupted { .. }
                | Self::Compacting
                | Self::CompactionEnded { .. }
                | Self::Ended
        )
    }

    pub(super) const fn kind(&self) -> LifecycleSignalKind {
        match self {
            Self::Registered => LifecycleSignalKind::Registered,
            Self::TurnStarted { .. } => LifecycleSignalKind::TurnStarted,
            Self::TurnEnded { .. } | Self::TurnInterrupted { .. } => LifecycleSignalKind::TurnEnded,
            Self::SubagentStarted => LifecycleSignalKind::SubagentStarted,
            Self::SubagentStopped { .. } => LifecycleSignalKind::SubagentStopped,
            Self::ToolUsed { .. } => LifecycleSignalKind::ToolUsed,
            Self::AwaitingInput { .. } | Self::AskResolved { .. } => {
                LifecycleSignalKind::AwaitingInput
            }
            Self::Compacting => LifecycleSignalKind::Compacting,
            Self::CompactionEnded { .. } => LifecycleSignalKind::CompactionEnded,
            Self::Ended => LifecycleSignalKind::Ended,
            Self::Lost => LifecycleSignalKind::Lost,
        }
    }

    pub const fn establishes_identity(&self) -> bool {
        matches!(self, Self::Registered | Self::SubagentStarted)
    }

    pub const fn tag(&self) -> &'static str {
        match self {
            Self::TurnInterrupted { .. } => "turn_interrupted",
            Self::AskResolved { .. } => "ask_resolved",
            _ => self.kind().short_label(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnPhase {
    #[default]
    Idle,
    Reasoning,
    Acting,
    Parked,
}

impl TurnPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Reasoning => "reasoning",
            Self::Acting => "acting",
            Self::Parked => "parked",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LifecycleState {
    pub status: AgentStatus,
    pub phase: TurnPhase,
    pub compacting: bool,
}

const SUPERSEDED_TURN_REPORT_REASON: &str = "turn report for a turn a later start superseded";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionKind {
    Normal,
    Reconciled {
        from: AgentStatus,
        reason: &'static str,
    },
    Ignored {
        reason: &'static str,
    },
}

impl TransitionKind {
    pub(crate) fn from_replay(transition: &LifecycleTransition) -> Self {
        match transition {
            LifecycleTransition::Normal => Self::Normal,
            LifecycleTransition::Reconciled { from, .. } => Self::Reconciled {
                from: *from,
                reason: "recovered hook transition",
            },
            LifecycleTransition::Ignored { reason } => Self::Ignored {
                reason: if reason == SUPERSEDED_TURN_REPORT_REASON {
                    SUPERSEDED_TURN_REPORT_REASON
                } else {
                    "recovered hook transition"
                },
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    pub next: LifecycleState,
    pub kind: TransitionKind,
    pub compaction_closed: bool,
    pub waiting_cleared: bool,
    pub opened_turn: bool,
    pub ping: Option<PingEdge>,
}

impl Transition {
    pub fn is_superseded_turn_report(self) -> bool {
        matches!(
            self.kind,
            TransitionKind::Ignored { reason } if reason == SUPERSEDED_TURN_REPORT_REASON
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PingEdge {
    Open,
    Close,
    Report,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PriorTurnIds<'a> {
    pub started: Option<&'a str>,
    pub superseded: Option<&'a str>,
    pub closed: Option<&'a str>,
}

pub(crate) fn turn_ids_after(
    prior: PriorTurnIds<'_>,
    signal: &LifecycleSignal,
    opened_turn: bool,
) -> (Option<String>, Option<String>, Option<String>) {
    let owned = |id: Option<&str>| id.map(str::to_owned);
    let (started, superseded) = match signal {
        LifecycleSignal::TurnStarted { turn_id } if turn_id.as_deref() != prior.started => {
            (turn_id.clone(), owned(prior.started.or(prior.superseded)))
        }
        _ => (owned(prior.started), owned(prior.superseded)),
    };
    let closed = match signal {
        LifecycleSignal::TurnInterrupted { turn_id }
        | LifecycleSignal::TurnEnded {
            parked_on_background: false,
            turn_id,
            ..
        } => turn_id.clone(),
        LifecycleSignal::Registered | LifecycleSignal::TurnStarted { .. } => None,
        _ if opened_turn => None,
        _ => owned(prior.closed),
    };
    (started, superseded, closed)
}

pub(crate) fn step(
    prev: Option<&LifecycleState>,
    open_ask_key: Option<&str>,
    turn_ids: PriorTurnIds<'_>,
    signal: &LifecycleSignal,
) -> Transition {
    let prior_status = prev.map(|p| p.status);
    let prior_phase = prev.map(|p| p.phase).unwrap_or_default();
    let was_compacting = prev.is_some_and(|p| p.compacting);
    let mut kind = TransitionKind::Normal;

    let ignored = if matches!(signal, LifecycleSignal::Lost) {
        Some("session lost (legacy replay marker)")
    } else if let LifecycleSignal::AskResolved { native_key } = signal {
        stale_ask_close(prior_status, open_ask_key, native_key.as_deref())
    } else if let LifecycleSignal::ToolUsed { native_key, .. } = signal
        && prior_status == Some(AgentStatus::Waiting)
        && open_ask_key.is_some()
        && open_ask_key != native_key.as_deref()
    {
        Some("sibling tool completed while a keyed ask is open")
    } else if let LifecycleSignal::ToolUsed {
        turn_id: Some(turn_id),
        ..
    } = signal
        && turn_ids.closed == Some(turn_id.as_str())
    {
        Some("tool reported after its turn closed")
    } else if let Some(reason) = stale_turn_report(signal, prior_status, turn_ids) {
        Some(reason)
    } else if let LifecycleSignal::TurnEnded {
        errored: false,
        parked_on_background: true,
        ..
    } = signal
        && prior_status == Some(AgentStatus::Waiting)
        && open_ask_key.is_some()
    {
        Some("turn parked on background work while a keyed ask is open")
    } else {
        None
    };
    if let Some(reason) = ignored {
        let status = prior_status.unwrap_or(AgentStatus::Idle);
        return Transition {
            next: LifecycleState {
                status,
                phase: if status == AgentStatus::Running {
                    prior_phase
                } else {
                    TurnPhase::Idle
                },
                compacting: was_compacting,
            },
            kind: TransitionKind::Ignored { reason },
            compaction_closed: false,
            waiting_cleared: false,
            opened_turn: false,
            ping: None,
        };
    }

    let compacting = matches!(signal, LifecycleSignal::Compacting);
    let status = map_status(signal, prior_status, prior_phase, &mut kind);
    let phase = map_phase(signal, prior_phase, status);
    let compaction_closed = was_compacting && !compacting;
    let waiting_cleared =
        prior_status == Some(AgentStatus::Waiting) && status != AgentStatus::Waiting;
    let opened_turn = opened_turn(signal, prior_status, prior_phase, status);

    if matches!(signal, LifecycleSignal::CompactionEnded { .. })
        && !was_compacting
        && matches!(kind, TransitionKind::Normal)
        && prior_status == Some(status)
        && prior_phase == phase
    {
        kind = TransitionKind::Ignored {
            reason: "compaction end without an open bracket",
        };
    }

    Transition {
        next: LifecycleState {
            status,
            phase,
            compacting,
        },
        kind,
        compaction_closed,
        waiting_cleared,
        opened_turn,
        ping: None,
    }
}

fn stale_turn_report(
    signal: &LifecycleSignal,
    prior_status: Option<AgentStatus>,
    turn_ids: PriorTurnIds<'_>,
) -> Option<&'static str> {
    let (LifecycleSignal::TurnEnded {
        turn_id: Some(report),
        ..
    }
    | LifecycleSignal::TurnInterrupted {
        turn_id: Some(report),
    }) = signal
    else {
        return None;
    };
    if turn_ids.started != Some(report.as_str()) {
        return (turn_ids.superseded == Some(report.as_str()))
            .then_some(SUPERSEDED_TURN_REPORT_REASON);
    }
    (matches!(signal, LifecycleSignal::TurnInterrupted { .. })
        && matches!(
            prior_status,
            Some(AgentStatus::Success | AgentStatus::Failed)
        ))
    .then_some("turn cancel after its turn already reported")
}

fn stale_ask_close(
    prior_status: Option<AgentStatus>,
    open_ask_key: Option<&str>,
    native_key: Option<&str>,
) -> Option<&'static str> {
    if prior_status != Some(AgentStatus::Waiting) {
        return Some("ask resolved outside a waiting row");
    }
    (open_ask_key.is_some() && native_key.is_some() && open_ask_key != native_key)
        .then_some("ask resolved for another open ask")
}

fn opened_turn(
    signal: &LifecycleSignal,
    prior_status: Option<AgentStatus>,
    prior_phase: TurnPhase,
    status: AgentStatus,
) -> bool {
    if matches!(signal, LifecycleSignal::TurnStarted { .. })
        && prior_status == Some(AgentStatus::Running)
        && prior_phase == TurnPhase::Parked
    {
        return false;
    }
    matches!(signal, LifecycleSignal::TurnStarted { .. })
        || (matches!(signal, LifecycleSignal::SubagentStarted) && status == AgentStatus::Running)
        || (status == AgentStatus::Running
            && !matches!(
                prior_status,
                Some(AgentStatus::Running | AgentStatus::Waiting)
            )
            && matches!(signal, LifecycleSignal::ToolUsed { .. }))
}

fn map_status(
    signal: &LifecycleSignal,
    prior_status: Option<AgentStatus>,
    prior_phase: TurnPhase,
    kind: &mut TransitionKind,
) -> AgentStatus {
    use AgentStatus::{Failed, Idle, Running, Success, Waiting};
    let prior = prior_status.unwrap_or(Idle);
    match signal {
        LifecycleSignal::Registered | LifecycleSignal::TurnInterrupted { .. } => Idle,
        LifecycleSignal::TurnStarted { .. } | LifecycleSignal::AskResolved { .. } => Running,
        LifecycleSignal::SubagentStarted if matches!(prior, Success | Failed) => {
            *kind = TransitionKind::Ignored {
                reason: "subagent start after a terminal stop",
            };
            prior
        }
        LifecycleSignal::SubagentStarted => Running,
        LifecycleSignal::AwaitingInput { .. } => Waiting,
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            ..
        } => Running,
        LifecycleSignal::TurnEnded { errored, .. }
        | LifecycleSignal::SubagentStopped { errored } => {
            if *errored {
                Failed
            } else {
                Success
            }
        }
        LifecycleSignal::ToolUsed { .. } => reconcile_activity(
            prior_status,
            prior_status.map_or(
                "tool used before session registered",
                |_| "tool used outside a running turn",
            ),
            kind,
        ),
        LifecycleSignal::Compacting if prior == Waiting => {
            *kind = TransitionKind::Reconciled {
                from: Waiting,
                reason: "compaction began while an ask was open",
            };
            Running
        }
        LifecycleSignal::CompactionEnded { .. } if prior == Waiting => Running,
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            ..
        } if prior == Running && prior_phase != TurnPhase::Parked => Idle,
        LifecycleSignal::Compacting | LifecycleSignal::CompactionEnded { .. } => prior,
        LifecycleSignal::Ended if matches!(prior, Running | Waiting) => Failed,
        LifecycleSignal::Ended => prior,
        // step returns early on LifecycleSignal::Lost before calling map_status.
        LifecycleSignal::Lost => unreachable!("legacy lost marker returns early"),
    }
}

fn reconcile_activity(
    prior_status: Option<AgentStatus>,
    reason: &'static str,
    kind: &mut TransitionKind,
) -> AgentStatus {
    match prior_status {
        Some(AgentStatus::Running | AgentStatus::Waiting) => AgentStatus::Running,
        Some(resting @ (AgentStatus::Idle | AgentStatus::Success)) => {
            *kind = TransitionKind::Reconciled {
                from: resting,
                reason,
            };
            AgentStatus::Running
        }
        Some(other) => other,
        None => {
            *kind = TransitionKind::Reconciled {
                from: AgentStatus::Idle,
                reason,
            };
            AgentStatus::Running
        }
    }
}

fn map_phase(signal: &LifecycleSignal, prior_phase: TurnPhase, status: AgentStatus) -> TurnPhase {
    let phase = match signal {
        LifecycleSignal::TurnStarted { .. } | LifecycleSignal::SubagentStarted => {
            TurnPhase::Reasoning
        }
        LifecycleSignal::AwaitingInput { .. } => TurnPhase::Idle,
        LifecycleSignal::AskResolved { .. } => TurnPhase::Acting,
        LifecycleSignal::ToolUsed { effect, .. } => {
            if *effect != ToolEffect::Editing && prior_phase == TurnPhase::Reasoning {
                TurnPhase::Reasoning
            } else {
                TurnPhase::Acting
            }
        }
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            ..
        } => TurnPhase::Parked,
        LifecycleSignal::Compacting => prior_phase,
        LifecycleSignal::CompactionEnded { .. } => prior_phase,
        LifecycleSignal::Registered
        | LifecycleSignal::Ended
        | LifecycleSignal::TurnEnded { .. }
        | LifecycleSignal::TurnInterrupted { .. }
        | LifecycleSignal::SubagentStopped { .. } => TurnPhase::Idle,
        // step returns early on LifecycleSignal::Lost before calling map_phase.
        LifecycleSignal::Lost => unreachable!("legacy lost marker returns early"),
    };
    if status == AgentStatus::Running {
        if phase == TurnPhase::Idle {
            TurnPhase::Reasoning
        } else {
            phase
        }
    } else {
        TurnPhase::Idle
    }
}

#[cfg(test)]
mod tests;
