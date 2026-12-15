//! The agent lifecycle state machine.
//!
//! This module is the single home for the directed transition graph that folds
//! a [`LifecycleSignal`] — the agent-agnostic *intent* an adapter reads off a
//! native hook event — onto the reduced [`LifecycleState`]. Both the snapshot
//! reducer (silently, on replay) and the hook ingestion path (with one-shot
//! anomaly logging) enter `AgentState::transition`, which delegates real edges
//! to the pure `step` function and handles edge-free state snapshots itself. See
//! [docs/internals/agents/model.md](../../../../docs/internals/agents/model.md).
//!
//! `step` is reused identically for a root agent and a subagent: the two levels
//! differ only in which signals are legal and how the entity is keyed, never in
//! the transition itself. The function is pure and total — an unexpected
//! `(state, signal)` pair never panics. It takes the signal's natural edge (the
//! agent is authoritative about its own activity) and tags the result
//! [`TransitionKind::Reconciled`] so the caller can log the drift rather than
//! silently absorbing it.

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
        /// Data-less lifecycle signal kinds every adapter declares explicitly.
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

/// Which native prompt is blocking the agent's own UI.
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

/// The agent-agnostic intent each native lifecycle event carries. An adapter's
/// `decode_hook` maps a native event onto exactly one of these (plus the
/// enrichment); it no longer decides an [`AgentStatus`].
///
/// Wire format is internally tagged on `signal` (snake_case), e.g.
/// `{"signal":"turn_ended","errored":false,"parked_on_background":false}`. It
/// rides the `agent.lifecycle` event params in place of the legacy bare status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "signal", rename_all = "snake_case")]
pub enum LifecycleSignal {
    /// A session registered fresh (Claude/Codex `SessionStart` sources other
    /// than `compact`, Pi `session_start`).
    Registered,
    /// A user turn began (`UserPromptSubmit`). On a parked running row this
    /// resumes the same logical turn instead of opening a fresh boundary. When
    /// the provider supplies its turn id, a later report carrying the id this
    /// start superseded belongs to an earlier turn and is dropped.
    TurnStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    /// A turn ended, carrying two independent facts. `errored` is the outcome,
    /// which status reads: an errored end fails the row whether or not it
    /// parked. `parked_on_background` says whether the turn closes, which turn
    /// closure, the terminal disposition and subagent correlation read: a
    /// parked end is the main thread waiting on still-in-flight work, so it
    /// closes nothing, and a clean parked end stays running rather than
    /// painting a false success. On a row waiting on a keyed ask a clean
    /// parked end is ignored: a script that raised the ask can outlive the
    /// turn, its card still open. A `turn_id` matching the superseded turn
    /// marks a late report from an earlier turn. A non-parked end records its
    /// id so matching tools cannot reopen the turn.
    TurnEnded {
        errored: bool,
        parked_on_background: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    /// A turn was canceled by the user or provider. This closes the turn
    /// without reporting either success or failure and leaves the session idle.
    /// Its provider turn id is remembered as closed, so a later tool carrying
    /// the same id is trailing output from the canceled turn rather than work.
    /// Like a turn end, a report for the superseded turn is dropped, and so is
    /// a cancel for a turn that already reported its verdict. Claude and Kiro
    /// never emit it: they report a user interrupt only as an `Interrupted`
    /// turn settle in the context sidecar, so a rule keyed on this signal also
    /// reads that settle.
    TurnInterrupted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
    },
    /// A subagent began (`SubagentStart`) — only ever observed for a child
    /// entity, keyed by its own child id.
    SubagentStarted,
    /// A subagent finished (`SubagentStop`) — the child entity resolves to
    /// failed when `errored`, else success. Defaulted so a `subagent_stopped`
    /// event written before the bit existed still replays.
    SubagentStopped {
        #[serde(default)]
        errored: bool,
    },
    /// A tool completed (`PostToolUse`) or non-blocking tool started
    /// (`PreToolUse`). Adapters emit this for every completed tool; a `name`
    /// makes the call durable for statistics, while unnamed proof needs a
    /// mutation or state change. A [`ToolEffect::Editing`] tool (Claude
    /// `Edit`/`Write`/…, Codex `apply_patch`) is the first edit of a turn that
    /// moves it from reasoning to acting. A tool carrying the id of the most
    /// recently closed turn (ended or interrupted) is ignored as trailing
    /// output rather than reopening that turn.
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
    /// The agent opened a native blocking prompt and is waiting for input in
    /// its own pane. Hook ingestion mints `ask_id`; adapters leave it absent.
    /// `granted_mode` carries the normalized permission mode the provider
    /// reported for this prompt when the hook names one.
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
    /// The native prompt behind a waiting row was answered or dismissed. It
    /// closes the wait whose key it carries and is no proof of activity: on any
    /// status but `Waiting` it is ignored, so a close that arrives after its turn
    /// settled leaves the row settled.
    AskResolved {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        native_key: Option<String>,
    },
    /// The agent began compacting its context window (Claude `PreCompact`,
    /// Codex `PreCompact`, Antigravity `PreInvocation` for a bare `/compact`).
    /// A transient head over the status it interrupts. It resolves one status
    /// it would otherwise carry: compaction runs only after the native prompt
    /// releases the pane, so it clears a waiting row and the ask behind it.
    Compacting,
    /// Context compaction finished or failed
    /// (Claude/Codex `PostCompact`, Claude/Codex `SessionStart` with
    /// `source = "compact"`, Pi `session_compact`/`session_compact_failed`,
    /// Antigravity `Stop` for a bare `/compact`). The transient compacting
    /// head lifts here when one is open. When the provider
    /// reports the trigger, automatic compaction resumes the turn it
    /// interrupted (a resting row stays resting) and manual `/compact` rests
    /// to idle. A provider with no trigger bit
    /// preserves the prior state. A failed close only lifts the transient head
    /// and preserves status.
    CompactionEnded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto: Option<bool>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        failed: bool,
        /// Whether this signal restates a compaction another event completes
        /// (such as `SessionStart` with `source = "compact"` on providers that
        /// also emit `PostCompact`). An echo lowers an open head and seeds a
        /// continuation row, and never counts or retires on its own.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        echo: bool,
    },
    /// The session ended (Claude `SessionEnd`/`offline`). The reducer stamps
    /// the durable row; `step` fails running or waiting rows and preserves
    /// resting statuses.
    Ended,
    /// The agent's pane disappeared because its mux session died. Retained so
    /// old `rimz.agent-lost` records remain parseable during log replay.
    Lost,
}

/// What a completed tool did to the workspace, ordered by strength. Editing
/// implies mutating: a file edit is a mutation, so the strongest effect
/// carries both facts. It rides the wire as the `mutates` and `edits` bits
/// (`edits` defaulted for records written before it existed); `edits` true
/// with `mutates` false reads as editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(from = "ToolFlags", into = "ToolFlags")]
pub enum ToolEffect {
    /// Read, searched, or failed: no proof of work on its own.
    Observed,
    /// Changed the workspace without editing a file, such as a shell command.
    Mutating,
    /// Edited a file, the file-editing subset of mutating tools.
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

/// Supervised-run terminal classification, distinct from the reducer outcome.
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
    /// Terminal disposition produced by one agent lifecycle signal.
    ///
    /// Hook ingestion uses this same predicate before extracting the final
    /// assistant message, so the deliverable and status transition stay in lockstep.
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

    /// Data-less kind for matrix rows and definition conformance.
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

    /// Whether this signal establishes a rollup identity when no prior row
    /// exists for the `(kind, agent_id)` key.
    pub const fn establishes_identity(&self) -> bool {
        matches!(self, Self::Registered | Self::SubagentStarted)
    }

    /// Stable serde tag for runtime wakeups and diagnostics.
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::TurnInterrupted { .. } => "turn_interrupted",
            Self::AskResolved { .. } => "ask_resolved",
            _ => self.kind().short_label(),
        }
    }
}

/// The shape of the running turn — the orthogonal axis next to
/// [`AgentStatus`]. One typed value where three independent bools (`thinking`,
/// `parked_on_background`, and the reducer's separate parked derivation) used
/// to live, so the illegal combinations (parked + thinking, a resting agent
/// mid-phase) are unrepresentable in the lifecycle rollup. Rollups carry a
/// non-idle phase only while `status == Running`; the sidebar display projection
/// deliberately retains `Parked` with `Success` while background work remains.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnPhase {
    /// Resting — the phase of every non-running status.
    #[default]
    Idle,
    /// The turn's pre-edit opening: reading, searching, reasoning. The sidebar
    /// paints the thinking head. Set by a turn (or child task) start,
    /// carried through non-editing tools.
    Reasoning,
    /// The turn has begun mutating the workspace — its first file-editing tool
    /// completed. The sidebar paints the working spinner. A phase that left
    /// reasoning never re-arms mid-turn.
    Acting,
    /// The main thread parked on still-in-flight background work after a clean
    /// turn end (Claude Code v2.1.145+). The rollup stays running; the sidebar
    /// projects success while retaining a secondary "background" marker.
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

/// The small reduced lifecycle state `step` owns — and the only fields it
/// writes. Everything else on the agent rollup (identity, task, prompt, model,
/// gauges, worktree, parent link, timestamps) is governed by the reducer's
/// field lifetimes, untouched by the state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LifecycleState {
    pub status: AgentStatus,
    /// The running turn's shape; [`TurnPhase::Idle`] outside `Running`.
    pub phase: TurnPhase,
    /// Whether the agent is mid-compaction — a transient head the sidebar
    /// paints over any base status, cleared when a real transition closes the bracket.
    /// Orthogonal to `phase`: compaction preserves the turn shape it interrupts.
    pub compacting: bool,
}

/// `TransitionKind::Ignored` reason emitted by [`stale_turn_report`] when a
/// turn report arrives for the turn a later `TurnStarted` superseded.
///
/// Persisted verbatim inside [`LifecycleTransition::Ignored`] in the event
/// log's replay record and matched by [`TransitionKind::from_replay`]. Never
/// reword this string: changing it breaks superseded-turn classification for
/// older logged receipts on crash-recovery replay.
const SUPERSEDED_TURN_REPORT_REASON: &str = "turn report for a turn a later start superseded";

/// How `step` classifies a transition. The reducer checks
/// [`Transition::is_superseded_turn_report`] to keep superseded turn reports
/// inert and otherwise ignores this tag; the ingestion path also logs
/// `Reconciled`/`Ignored` once per fresh event under the
/// `rimz::agent::lifecycle` target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionKind {
    /// An expected edge in the documented graph.
    Normal,
    /// The pair was a contradiction or otherwise unexpected; the machine took
    /// the safe edge (follow the signal) and records what it overrode and why.
    Reconciled {
        from: AgentStatus,
        reason: &'static str,
    },
    /// A no-op signal for this state — recorded so a flood of them is visible.
    Ignored { reason: &'static str },
}

impl TransitionKind {
    /// Rebuild a transition kind from a persisted replay record, preserving the
    /// superseded-turn reason so crash-recovery replay keeps those frames inert.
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

/// The outcome of one step: the next reduced state and how it was reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    pub next: LifecycleState,
    pub kind: TransitionKind,
    /// Compaction-head lowered: the prior state was compacting and this signal
    /// leaves it. Provider-neutral; whether the event completes a compaction is
    /// decided by `compaction_retires_usage` in the snapshot reducer.
    pub compaction_closed: bool,
    /// A waiting state was durably cleared without otherwise changing status.
    /// Blocking prompts normally resume through their own non-mutating
    /// PostToolUse answer edge, with the next PreToolUse as a backstop;
    /// recording that no-op is what clears `waiting_since` on replay.
    pub waiting_cleared: bool,
    /// A turn boundary opened or re-opened. Explicit starts stamp a fresh
    /// prompt boundary except when a prompt wakes a parked running row and
    /// resumes the same logical turn. An answered ask also resumes the same
    /// prompt boundary; other reconciled progress and auto-compaction resumes
    /// stamp only when they enter `Running` from a non-running prior state.
    pub opened_turn: bool,
    /// The signal is a ping-only turn's edge ([`TransitionKind::Ignored`] with
    /// `next` equal to the prior state): the fold stamps only the cache clock,
    /// and hook side effects that read as the agent's activity skip it.
    pub ping: Option<PingEdge>,
}

impl Transition {
    /// Whether `step` dropped a late turn report (`TurnEnded` or
    /// `TurnInterrupted`) whose provider turn id was superseded by a later turn
    /// start. The reducer and hook consumers leave the live turn and run
    /// untouched on these events while keeping the event in the log.
    pub fn is_superseded_turn_report(self) -> bool {
        matches!(
            self.kind,
            TransitionKind::Ignored { reason } if reason == SUPERSEDED_TURN_REPORT_REASON
        )
    }
}

/// How a signal touches a ping-only turn, which is no work of the agent's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PingEdge {
    /// A keepalive-only prompt opened a turn from rest.
    Open,
    /// The open ping's own turn closed: the cache request completed.
    Close,
    /// A report for a real turn the row already knows arrived while the ping
    /// was open: ignored, and the ping stays open.
    Report,
}

/// Provider turn ids the prior record remembers, which [`step`] correlates
/// id-bearing signals against. All are absent for providers without turn ids.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PriorTurnIds<'a> {
    /// The most recent turn start's id; an id-less start clears it.
    pub started: Option<&'a str>,
    /// The id `started` held before a start with another id replaced it.
    pub superseded: Option<&'a str>,
    /// The most recent non-parked end's or interruption's id.
    pub closed: Option<&'a str>,
}

/// The `(started, superseded, closed)` turn ids a record carries once
/// `signal` folds onto one whose prior ids are `prior`. Only a turn start
/// moves the first two, and a repeated start for the open turn keeps both.
/// An interruption or non-parked end records its id, even for an ignored report;
/// an id-less close clears it. A parked end carries it. Registration, a turn
/// start, or any opened turn clears it.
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

/// Fold one [`LifecycleSignal`] onto the prior [`LifecycleState`]. Pure and
/// total: any `(prev, signal)` pair returns a `Transition` and never panics.
///
/// Decide any new `Ignored` edge in `step`'s early-return chain and test it from a
/// `compacting: true` prior; returning `Ignored` inside `map_status` still runs
/// `step`'s tail and closes the compaction bracket.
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

    // `Lost` is kept as an ignored marker for backward-compatible log replay.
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
                // A valid prior already rests at `Idle` outside `Running`.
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

    // Compaction is the one signal that preserves the prior status; it is a
    // transient head, not a transition. Every other signal clears the head.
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

/// Why a turn report must not touch the row, when it carries a provider turn id
/// the row can correlate. A report for the turn a later start superseded
/// arrived late (Grok dispatches a canceled turn's report off its command loop,
/// so it can land after the next prompt). A cancel for the started turn after
/// that turn already reported its verdict cannot un-report it; a later verdict
/// for the same turn still applies, since a continuation round reports again.
/// A report with an id the row never saw applies: its start was missed.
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

/// Why an ask close must not touch the row: only a waiting row has an ask to
/// close, and a keyed close for another ask leaves the open one waiting.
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
        // `stale_ask_close` returned early for every prior state of an
        // `AskResolved` but `Waiting`.
        LifecycleSignal::TurnStarted { .. } | LifecycleSignal::AskResolved { .. } => Running,
        LifecycleSignal::SubagentStarted if matches!(prior, Success | Failed) => {
            *kind = TransitionKind::Ignored {
                reason: "subagent start after a terminal stop",
            };
            prior
        }
        LifecycleSignal::SubagentStarted => Running,
        LifecycleSignal::AwaitingInput { .. } => Waiting,
        // The main thread parked on background work — not a turn end, so the
        // row stays live. A designed edge, tagged `Normal`.
        LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: true,
            ..
        } => Running,
        // A finished child resolves to a terminal verdict, so the parent's
        // expanded list reads `✓`/`!` instead of a resting `○`.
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
        // Compaction preserves status; only the head is stamped. Waiting is the
        // one status it resolves rather than preserves: a compaction runs only
        // once the native prompt has released the pane, so the signal is proof
        // the ask the row was blocked on is gone — including the dismissal
        // (`esc`) that reaches RimZ through no hook of its own.
        LifecycleSignal::Compacting if prior == Waiting => {
            *kind = TransitionKind::Reconciled {
                from: Waiting,
                reason: "compaction began while an ask was open",
            };
            Running
        }
        LifecycleSignal::CompactionEnded { .. } if prior == Waiting => Running,
        // A stale running row rests: the manual close proves the user typed at
        // the prompt, and no Stop will end the turn the row remembers. A parked
        // row already ended its foreground turn and is waiting on background
        // work, so the manual close keeps it parked. An automatic close resumes
        // only the turn it interrupted, so it preserves.
        LifecycleSignal::CompactionEnded {
            auto: Some(false),
            failed: false,
            ..
        } if prior == Running && prior_phase != TurnPhase::Parked => Idle,
        LifecycleSignal::Compacting | LifecycleSignal::CompactionEnded { .. } => prior,
        // A session ending mid-turn delivered nothing, matching
        // `terminal_disposition` and the supervised run's failed verdict.
        LifecycleSignal::Ended if matches!(prior, Running | Waiting) => Failed,
        LifecycleSignal::Ended => prior,
        // Handled above.
        LifecycleSignal::Lost => unreachable!("legacy lost marker returns early"),
    }
}

/// Proof of resumed activity reconciles resting state without hiding attention
/// or terminal outcomes already recorded for the agent.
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
    // The turn phase: a fresh turn (or child task) opens reasoning; its first
    // file edit moves it to acting; a clean end parking on background work
    // parks it; any other boundary rests it. Compaction preserves the phase
    // like it preserves the status.
    let phase = match signal {
        LifecycleSignal::TurnStarted { .. } | LifecycleSignal::SubagentStarted => {
            TurnPhase::Reasoning
        }
        LifecycleSignal::AwaitingInput { .. } => TurnPhase::Idle,
        // A shell command during the reasoning phase is work, but the turn has
        // still written nothing — the thinking head carries forward. Anywhere else a
        // completed tool is visible work (acting): a phase that left reasoning
        // never re-arms mid-turn, and a parked turn that runs a tool is
        // visibly back at work.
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
        // Handled above.
        LifecycleSignal::Lost => unreachable!("legacy lost marker returns early"),
    };
    // The phase axis exists only inside a running turn — a resting or
    // attention status always reads `Idle`, by construction.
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
