//! Adapter support element catalog for replay verification and reporting.
//!
//! Single home for the catalog's area taxonomy, applicability rules, checked and unchecked
//! observation elements, action elements derived from [`ActionVariant::ALL`], and the ordered
//! `USABLE` element list. Reporting only: no production runtime decision reads this catalog.

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::action_report::{ActionFamily, ActionVariant};
use super::definition::{AgentSpec, RequestStartRecord};
use super::samples::Checkpoint;
use super::state::AgentStatus;

/// Functional area grouping catalog elements, in serialized report order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Area {
    State,
    LiveFigures,
    History,
    Account,
    Asks,
    Subagents,
    Control,
    Launch,
}

impl Area {
    /// All eight areas in canonical serialized order.
    pub(super) const ALL: [Self; 8] = [
        Self::State,
        Self::LiveFigures,
        Self::History,
        Self::Account,
        Self::Asks,
        Self::Subagents,
        Self::Control,
        Self::Launch,
    ];

    /// Stable serialized area identifier.
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::LiveFigures => "live_figures",
            Self::History => "history",
            Self::Account => "account",
            Self::Asks => "asks",
            Self::Subagents => "subagents",
            Self::Control => "control",
            Self::Launch => "launch",
        }
    }

    /// Area owning one [`ActionFamily`].
    pub(super) const fn for_action_family(family: ActionFamily) -> Self {
        match family {
            ActionFamily::Deliver | ActionFamily::Compact | ActionFamily::InjectContext => {
                Self::Control
            }
            ActionFamily::Answer => Self::Asks,
            ActionFamily::NativeChild | ActionFamily::BackgroundTask => Self::Subagents,
            ActionFamily::LaunchSettings | ActionFamily::IntegrationSetup => Self::Launch,
            ActionFamily::CreditRedemption => Self::Account,
        }
    }
}

/// Which built-in adapters a catalog element applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Applicability {
    /// Applies to every built-in adapter.
    Always,
    /// Applies to every built-in adapter except the documented canonical kinds listed here.
    Except(&'static [&'static str]),
    /// Applies unless the adapter's action report reports `no_request_path`.
    UnlessNoRequestPath,
}

impl Applicability {
    /// Whether this applicability rule explicitly excepts built-in adapter `kind`.
    pub(super) fn excepts(self, kind: &str) -> bool {
        matches!(self, Self::Except(kinds) if kinds.contains(&kind))
    }
}

/// Checkpoint assertion that witnesses an observation element during corpus replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CheckWitness {
    /// A checkpoint in the scenario asserts this projected card [`AgentStatus`].
    Status(AgentStatus),
    /// A checkpoint in the scenario asserts `context_fill_pct`.
    ContextFillPct,
}

impl CheckWitness {
    /// Whether `checkpoint` asserts this witness.
    pub(super) fn matches(self, checkpoint: &Checkpoint) -> bool {
        match self {
            Self::Status(expected) => checkpoint.status == Some(expected),
            Self::ContextFillPct => checkpoint.context_fill_pct.is_some(),
        }
    }
}

impl Serialize for CheckWitness {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::Status(status) => map.serialize_entry("status", status)?,
            Self::ContextFillPct => map.serialize_entry("context_fill_pct", &true)?,
        }
        map.end()
    }
}

/// Replay check binding an observation element to one scenario and checkpoint witness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct ElementCheck {
    pub(super) scenario: &'static str,
    pub(super) witness: CheckWitness,
}

/// Typed capability fact on [`AgentSpec`] proving an observation element cannot be provided.
///
/// Each variant names the runtime-read fact that proves the element unsupported, never hand-drawn
/// coverage annotations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum ObservationUnsupportedReason {
    /// `Capabilities::request_start_record.covers(Some(version))` is false.
    RequestStartsUnrecorded,
    /// `AgentSpec::tools.input_key` is `None`.
    NoToolInputKey,
    /// `Capabilities::daemon_hooked_sessions` is false.
    NoDaemonHookedSessions,
    /// `AgentSpec::default_context_window` is `None`.
    NoDefaultContextWindow,
    /// `AgentSpec::plan_capacities` is `None`.
    NoPlanCapacities,
    /// `Capabilities::permission_before_auto_review` is false.
    NoAutoReviewPermission,
}

impl ObservationUnsupportedReason {
    /// Every defined observation unsupported reason in canonical order.
    #[cfg(test)]
    pub(super) const ALL: [Self; 6] = [
        Self::RequestStartsUnrecorded,
        Self::NoToolInputKey,
        Self::NoDaemonHookedSessions,
        Self::NoDefaultContextWindow,
        Self::NoPlanCapacities,
        Self::NoAutoReviewPermission,
    ];

    /// Stable snake_case identifier serialized into `ElementOutcome::Unsupported`.
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::RequestStartsUnrecorded => "request_starts_unrecorded",
            Self::NoToolInputKey => "no_tool_input_key",
            Self::NoDaemonHookedSessions => "no_daemon_hooked_sessions",
            Self::NoDefaultContextWindow => "no_default_context_window",
            Self::NoPlanCapacities => "no_plan_capacities",
            Self::NoAutoReviewPermission => "no_auto_review_permission",
        }
    }

    /// Whether this typed fact proves the element unsupported for `spec` at `version` (or across
    /// all versions when `version` is `None`).
    pub(super) fn applies(self, spec: &AgentSpec, version: Option<&str>) -> bool {
        match self {
            Self::RequestStartsUnrecorded => match version {
                Some(version) => !spec.capabilities.request_start_record.covers(Some(version)),
                None => matches!(
                    spec.capabilities.request_start_record,
                    RequestStartRecord::Unrecorded
                ),
            },
            Self::NoToolInputKey => spec.tools.input_key.is_none(),
            Self::NoDaemonHookedSessions => !spec.capabilities.daemon_hooked_sessions,
            Self::NoDefaultContextWindow => spec.default_context_window.is_none(),
            Self::NoPlanCapacities => spec.plan_capacities.is_none(),
            Self::NoAutoReviewPermission => !spec.capabilities.permission_before_auto_review,
        }
    }
}

/// One adapter-supplied observational catalog element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ObservationElement {
    pub(super) id: &'static str,
    pub(super) row: &'static str,
    pub(super) area: Area,
    pub(super) applicability: Applicability,
    pub(super) predicate: &'static str,
    pub(super) check: Option<ElementCheck>,
    pub(super) unsupported_if: Option<ObservationUnsupportedReason>,
}

impl ObservationElement {
    /// Construct an unchecked observation element applicable to all built-in adapters.
    pub(super) const fn new(
        id: &'static str,
        row: &'static str,
        area: Area,
        predicate: &'static str,
    ) -> Self {
        Self {
            id,
            row,
            area,
            applicability: Applicability::Always,
            predicate,
            check: None,
            unsupported_if: None,
        }
    }

    /// Restrict applicability to built-in adapters outside `kinds` (documented n/a cells only).
    pub(super) const fn except(mut self, kinds: &'static [&'static str]) -> Self {
        self.applicability = Applicability::Except(kinds);
        self
    }

    /// Bind this element to a replay scenario and checkpoint witness.
    pub(super) const fn with_check(
        mut self,
        scenario: &'static str,
        witness: CheckWitness,
    ) -> Self {
        self.check = Some(ElementCheck { scenario, witness });
        self
    }

    /// Bind this element to the typed capability fact proving it unsupported on an adapter.
    pub(super) const fn unsupported_if(mut self, reason: ObservationUnsupportedReason) -> Self {
        self.unsupported_if = Some(reason);
        self
    }
}

/// One RimZ-to-agent action catalog element derived from [`ActionVariant`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActionElement {
    pub(super) variant: ActionVariant,
    pub(super) area: Area,
    pub(super) applicability: Applicability,
}

impl ActionElement {
    pub(super) const fn from_variant(variant: ActionVariant) -> Self {
        Self {
            variant,
            area: Area::for_action_family(variant.family()),
            applicability: Applicability::UnlessNoRequestPath,
        }
    }

    pub(super) const fn id(self) -> &'static str {
        self.variant.id()
    }
}

/// One entry in the unified catalog (either an observation or an action element).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CatalogElement {
    Observation(ObservationElement),
    Action(ActionElement),
}

impl CatalogElement {
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::Observation(element) => element.id,
            Self::Action(element) => element.id(),
        }
    }
}

#[derive(Serialize)]
struct SerializedObservationElement {
    id: &'static str,
    row: &'static str,
    area: Area,
    applicability: Applicability,
    kind: &'static str,
    predicate: &'static str,
    check: Option<ElementCheck>,
}

#[derive(Serialize)]
struct SerializedActionElement {
    id: &'static str,
    area: Area,
    applicability: Applicability,
    kind: &'static str,
}

impl Serialize for CatalogElement {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match *self {
            Self::Observation(element) => SerializedObservationElement {
                id: element.id,
                row: element.row,
                area: element.area,
                applicability: element.applicability,
                kind: "observation",
                predicate: element.predicate,
                check: element.check,
            }
            .serialize(serializer),
            Self::Action(element) => SerializedActionElement {
                id: element.id(),
                area: element.area,
                applicability: element.applicability,
                kind: "action",
            }
            .serialize(serializer),
        }
    }
}

/// Ordered list of the eight Usable-tier element ids.
pub(super) const USABLE: [&str; 8] = [
    "state.turn_starts",
    "state.turn_ends",
    "asks.permission_waiting",
    "asks.question_waiting",
    "live_figures.context_fill",
    "deliver.interrupt",
    "deliver.send_now",
    "deliver.queue",
];

/// Adapter-supplied observation elements, grouped in [`Area::ALL`] order.
pub(super) const OBSERVATION_ELEMENTS: &[ObservationElement] = &[
    // State (39)
    ObservationElement::new(
        "state.card_before_first_prompt",
        "S1",
        Area::State,
        "A projected card (SidebarRow with AgentCard::status idle and non-provisional SidebarRow::id) appears before the first prompt.",
    ),
    ObservationElement::new(
        "state.hand_started_session",
        "S3",
        Area::State,
        "Projected card (SidebarRow::id and SidebarRow::pane) binds a hand-started room-pane session to its provider session id.",
    ),
    ObservationElement::new(
        "state.resumed_session_attaches",
        "S4",
        Area::State,
        "Projected card (SidebarRow::id and SidebarRow::pane) attaches to the resumed provider session before a new prompt.",
    ),
    ObservationElement::new(
        "state.daemon_session_tracked",
        "S5",
        Area::State,
        "A session owned by a provider background server projects a live AgentCard in the snapshot without a local pane process.",
    ),
    ObservationElement::new(
        "state.turn_starts",
        "S7",
        Area::State,
        "Projected card status (AgentCard::status) becomes running when a prompt starts a turn.",
    )
    .with_check("turn_starts", CheckWitness::Status(AgentStatus::Running)),
    ObservationElement::new(
        "state.prompt_shown",
        "S8",
        Area::State,
        "Projected card prompt and activity text (AgentCard::first_prompt, AgentCard::prompt, and AgentCard::activity_description) reflect what the user typed.",
    ),
    ObservationElement::new(
        "state.mid_turn_description_updates",
        "S9",
        Area::State,
        "Projected card latest prompt (AgentCard::prompt, and AgentCard::activity_description when no earlier label pins it) updates when a message is taken in mid-turn.",
    ),
    ObservationElement::new(
        "state.turn_ends",
        "S10",
        Area::State,
        "Projected card status (AgentCard::status) becomes success when a normal reply ends the turn.",
    )
    .with_check("turn_ends", CheckWitness::Status(AgentStatus::Success)),
    ObservationElement::new(
        "state.turn_error_label",
        "S11",
        Area::State,
        "Projected card status (AgentCard::status) leaves running and AgentCard::turn_error_label carries the provider error text.",
    ),
    ObservationElement::new(
        "state.turn_limit_outcome",
        "S12",
        Area::State,
        "Projected card status (AgentCard::status) becomes failed or paused rather than success when a turn hits a turn or token limit.",
    ),
    ObservationElement::new(
        "state.denial_vs_interrupt",
        "S13",
        Area::State,
        "Projected card status (AgentCard::status) settles to idle on Escape interruption and to failed with AgentCard::turn_error_label on a provider denial or refusal.",
    ),
    ObservationElement::new(
        "state.pre_tool_activity",
        "S17",
        Area::State,
        "Projected row activity (SidebarRow::last_activity) and running state update from a pre-tool signal before the tool completes.",
    ),
    ObservationElement::new(
        "state.tool_call_counted",
        "S18",
        Area::State,
        "Projected card tool tally (AgentCard::tool_calls) increments the completed tool's count under its reported name.",
    ),
    ObservationElement::new(
        "state.tool_loop_warning",
        "S19",
        Area::State,
        "Projected card repeat tracker (AgentCard::tool_repeat) records consecutive identical tool calls for the loop warning.",
    )
    .unsupported_if(ObservationUnsupportedReason::NoToolInputKey),
    ObservationElement::new(
        "state.tool_effect_phase",
        "S20",
        Area::State,
        "Projected card phase (AgentCard::phase) becomes acting on a file-editing tool and stays reasoning on non-editing tool progress.",
    ),
    ObservationElement::new(
        "state.manual_compact_starts",
        "S25",
        Area::State,
        "Projected card compaction flag (AgentCard::compacting) becomes true when manual compaction starts.",
    ),
    ObservationElement::new(
        "state.compaction_finishes",
        "S26",
        Area::State,
        "Projected card compaction flag (AgentCard::compacting) clears and AgentCard::compaction_count increments when compaction finishes.",
    ),
    ObservationElement::new(
        "state.clean_session_exit",
        "S29",
        Area::State,
        "Clean session exit removes the session's AgentCard from the projected live SidebarSnapshot rows.",
    ),
    ObservationElement::new(
        "state.closed_daemon_reaped",
        "S32",
        Area::State,
        "A server-backed session absent from DaemonSessionEvidence::loaded_session_ids is reaped so its AgentCard leaves the projected snapshot.",
    )
    .unsupported_if(ObservationUnsupportedReason::NoDaemonHookedSessions),
    ObservationElement::new(
        "state.hookless_turn_error",
        "S33",
        Area::State,
        "Projected card status (AgentCard::status) becomes failed or paused with AgentCard::turn_error_label from context turn_error when no Stop hook arrived.",
    ),
    ObservationElement::new(
        "state.no_request_alert",
        "S35",
        Area::State,
        "Projected card status (AgentCard::status) becomes waiting with a no-request AgentCard::turn_error_label when no recorded_request_at arrives after turn start.",
    )
    .unsupported_if(ObservationUnsupportedReason::RequestStartsUnrecorded),
    ObservationElement::new(
        "state.follows_fresh_clear",
        "S36",
        Area::State,
        "The pane's projected card (SidebarRow::id) switches to the new SessionOrigin::Fresh session after /clear without duplicating the card.",
    ),
    ObservationElement::new(
        "state.follows_same_pane_fork",
        "S37",
        Area::State,
        "The pane's projected card (SidebarRow::id) switches to the SessionOrigin::Forked session in the same pane.",
    ),
    ObservationElement::new(
        "state.follows_compact_rotation",
        "S39",
        Area::State,
        "The pane's projected card (SidebarRow::id) follows the compacted_from successor session while preserving card continuity (AgentCard::registered_at).",
    )
    .except(&["antigravity"]),
    ObservationElement::new(
        "state.rewind_updates_card",
        "S40",
        Area::State,
        "Rewinding a conversation updates the existing AgentCard for the same SidebarRow::id without creating a second card.",
    ),
    ObservationElement::new(
        "state.model_live_switches",
        "S41",
        Area::State,
        "Projected card model (AgentCard::context.model_id and AgentCard::model) reflects the active model and updates on live model switches.",
    ),
    ObservationElement::new(
        "state.reasoning_effort",
        "S42",
        Area::State,
        "Projected card effort (AgentCard::context.effort and AgentCard::effort) reports the session's active reasoning effort.",
    ),
    ObservationElement::new(
        "state.thinking_label",
        "S43",
        Area::State,
        "Projected card context (AgentCard::context.thinking_enabled) reports true when thinking is enabled without a named effort level.",
    ),
    ObservationElement::new(
        "state.fast_mode_live",
        "S44",
        Area::State,
        "Projected card fast-mode flag (AgentCard::fast) follows live fast-mode toggles reported in AgentContext::fast.",
    ),
    ObservationElement::new(
        "state.session_title_description",
        "S47",
        Area::State,
        "Projected card activity text (AgentCard::activity_description) uses AgentContext::session_name when the session has a title.",
    ),
    ObservationElement::new(
        "state.usage_limit_pauses",
        "S50",
        Area::State,
        "Projected card status (AgentCard::status) becomes paused with AgentCard::turn_error_label rather than failed on a usage-limit error.",
    ),
    ObservationElement::new(
        "state.overload_pauses",
        "S53",
        Area::State,
        "Projected card status (AgentCard::status) becomes paused with AgentCard::turn_error_label when the provider reports overload.",
    ),
    ObservationElement::new(
        "state.late_tool_ignored",
        "S56",
        Area::State,
        "Projected card status (AgentCard::status) remains settled when a late ToolUsed arrives carrying the ended turn's turn_id.",
    ),
    ObservationElement::new(
        "state.editing_phase",
        "S62",
        Area::State,
        "Projected card phase (AgentCard::phase) advances to acting once the turn observes its first ToolEffect::Editing call.",
    ),
    ObservationElement::new(
        "state.non_edit_progress",
        "S63",
        Area::State,
        "Non-editing tool progress advances SidebarRow::last_activity while leaving AgentCard::phase at reasoning rather than acting.",
    ),
    ObservationElement::new(
        "state.hookless_review_settles",
        "S65",
        Area::State,
        "Projected card status (AgentCard::status) settles to success from TurnSettleOutcome::Complete when a review finishes without a Stop hook.",
    ),
    ObservationElement::new(
        "state.manual_compact_releases",
        "S66",
        Area::State,
        "Projected card status (AgentCard::status) settles to idle when a manual CompactionEnded (auto: Some(false)) finishes over a stale running or waiting state.",
    ),
    ObservationElement::new(
        "state.safety_outage_pauses",
        "S67",
        Area::State,
        "Projected card status (AgentCard::status) becomes paused with an outage AgentCard::turn_error_label rather than failed on a safety-check outage.",
    ),
    ObservationElement::new(
        "state.side_question_isolated",
        "S70",
        Area::State,
        "A SessionOrigin::SideConversation creates no SidebarRow and leaves the main pane's AgentCard status, id, and prompt unchanged.",
    ),
    // LiveFigures (15)
    ObservationElement::new(
        "live_figures.context_fill",
        "F1",
        Area::LiveFigures,
        "Projected card context fill (AgentCard::context_gauge_percent) reports the context window percentage.",
    )
    .with_check("context_fill", CheckWitness::ContextFillPct),
    ObservationElement::new(
        "live_figures.context_window_size",
        "F2",
        Area::LiveFigures,
        "Projected card context meter (AgentCard::context.tokens.context_window_size and SidebarRow::context_meter capacity) reports the model's window size.",
    ),
    ObservationElement::new(
        "live_figures.compaction_point_scale",
        "F3",
        Area::LiveFigures,
        "Projected card context meter (SidebarRow::context_meter under compaction scale) sets compact_at and scales percent to NativeCompaction::point.",
    ),
    ObservationElement::new(
        "live_figures.post_compaction_estimate",
        "F4",
        Area::LiveFigures,
        "Projected card usage and context meter (AgentCard::usage.total_tokens and ContextMeterReading::estimated_percent) report a post-compaction estimate while compacted_unmeasured is true.",
    ),
    ObservationElement::new(
        "live_figures.latest_fresh_input",
        "F6",
        Area::LiveFigures,
        "Projected card call split (AgentCard::call_split().fresh_input) reports the latest call's uncached input tokens.",
    ),
    ObservationElement::new(
        "live_figures.latest_output_tokens",
        "F7",
        Area::LiveFigures,
        "Projected card call split (AgentCard::call_split().output) reports the latest call's output tokens.",
    ),
    ObservationElement::new(
        "live_figures.latest_cache_read",
        "F8",
        Area::LiveFigures,
        "Projected card call split (AgentCard::call_split().cache_read) reports the latest call's cache-read tokens for the window bar.",
    ),
    ObservationElement::new(
        "live_figures.latest_cache_write",
        "F9",
        Area::LiveFigures,
        "Projected card call split (AgentCard::call_split().cache_write) reports the latest call's cache-write tokens.",
    ),
    ObservationElement::new(
        "live_figures.session_token_totals",
        "F11",
        Area::LiveFigures,
        "Projected card context (AgentCard::context.tokens.session_usage) maintains cumulative session token totals.",
    ),
    ObservationElement::new(
        "live_figures.session_cache_hit",
        "F12",
        Area::LiveFigures,
        "Projected card context (AgentCard::context.tokens.session_usage.cache_hit_percent) yields the session's cache-hit percentage.",
    ),
    ObservationElement::new(
        "live_figures.prompt_cache_countdown",
        "F14",
        Area::LiveFigures,
        "Projected card cache clock (AgentCard::cache) carries a finite ceiling_secs and last_request_at for the prompt-cache expiry countdown.",
    ),
    ObservationElement::new(
        "live_figures.session_elapsed_times",
        "F17",
        Area::LiveFigures,
        "Projected card session context (AgentCard::context.cost) carries total_duration_ms and total_api_duration_ms.",
    ),
    ObservationElement::new(
        "live_figures.session_lines_changed",
        "F18",
        Area::LiveFigures,
        "Projected card session context (AgentCard::context.cost) carries total_lines_added and total_lines_removed.",
    ),
    ObservationElement::new(
        "live_figures.live_session_cost",
        "F20",
        Area::LiveFigures,
        "Projected card cost (AgentCard::cost_usd) reports cumulative session dollars while the turn is still running.",
    ),
    ObservationElement::new(
        "live_figures.default_window_fill",
        "C29",
        Area::LiveFigures,
        "Projected card context fill (AgentCard::context_gauge_percent and AgentCard::usage.context_window) resolves via AgentSpec::default_context_window before the agent reports a window.",
    )
    .unsupported_if(ObservationUnsupportedReason::NoDefaultContextWindow),
    // History (14)
    ObservationElement::new(
        "history.details_effort_tokens",
        "F25",
        Area::History,
        "Agent details (rimz agents show AgentReportEntry::stats) populate token totals from transcript EffortTokens without live session counters.",
    ),
    ObservationElement::new(
        "history.replay_finds_transcript",
        "F26",
        Area::History,
        "Replay (rimz agents history and SpendingCapability::session_transcript) resolves a previous conversation's transcript file on disk.",
    ),
    ObservationElement::new(
        "history.replay_readable_messages",
        "F27",
        Area::History,
        "Replay (rimz agents history via read_transcript_messages) emits readable TranscriptMessage turns rather than raw tool records.",
    ),
    ObservationElement::new(
        "history.stats_outside_rimz",
        "F29",
        Area::History,
        "rimz stats totals include sessions discovered directly from SpendingCapability::spending_sources outside RimZ.",
    ),
    ObservationElement::new(
        "history.spend_project_origin",
        "F31",
        Area::History,
        "Workspace spend reports (WorkspaceSpendingCache via SpendParse::origin) attribute parsed session spend to its project or worktree.",
    ),
    ObservationElement::new(
        "history.historical_input_output",
        "F32",
        Area::History,
        "rimz stats historical windows (SpendWindow and stats JSON input/output fields) aggregate CachedEntry::{input, output}.",
    ),
    ObservationElement::new(
        "history.historical_cache_reads",
        "F33",
        Area::History,
        "rimz stats historical totals and cache-hit share (SpendWindow::cache_read and cache_hit_percent) include CachedEntry::cache_read.",
    ),
    ObservationElement::new(
        "history.historical_cache_writes",
        "F34",
        Area::History,
        "rimz stats spend windows and rimz agents show (EffortTokens::cache_write) count CachedEntry::cache_write tokens and their priced cost.",
    ),
    ObservationElement::new(
        "history.model_spend_dollars",
        "F36",
        Area::History,
        "rimz stats model breakdown (ModelJson::{model, usd} and the Models panel) shows estimated historical dollars by model.",
    ),
    ObservationElement::new(
        "history.fast_mode_pricing",
        "F37",
        Area::History,
        "rimz stats historical spend (CachedEntry::cost_usd priced from fast/has_speed) reflects fast-tier pricing separately from standard requests.",
    ),
    ObservationElement::new(
        "history.spend_dedup",
        "F41",
        Area::History,
        "rimz stats totals deduplicate resumed, forked, or archived transcripts via CachedEntry::{message_id, request_id, dedup_key} without double-charging.",
    ),
    ObservationElement::new(
        "history.subagent_historical_spend",
        "F42",
        Area::History,
        "rimz stats totals and rimz agents show effort include subagent transcripts discovered through SpendingCapability::spending_sources.",
    ),
    ObservationElement::new(
        "history.stats_tool_counts",
        "F43",
        Area::History,
        "rimz stats JSON (SpendWindow::{tool_calls, tools} on windows, models, and providers) reports historical named tool counts from CachedEntry::tool_calls.",
    ),
    ObservationElement::new(
        "history.model_tokens_per_sec",
        "F44",
        Area::History,
        "rimz stats model and provider breakdowns (SpendWindow::tokens_per_sec and ModelJson::tokens_per_sec) show retrospective output tokens per second from CachedEntry::timing.",
    ),
    // Account (13)
    ObservationElement::new(
        "account.provider_login_id",
        "F46",
        Area::Account,
        "rimz accounts (ProviderReport::account_id) displays the active provider login identifier.",
    ),
    ObservationElement::new(
        "account.subscription_plan",
        "F47",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::plan) and rimz accounts (ProviderReport::{plan, plan_label}) show the subscription plan tier and name.",
    ),
    ObservationElement::new(
        "account.billing_mode",
        "F49",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::metered) and rimz accounts (ProviderReport::metered) distinguish subscription metering from API-key billing.",
    ),
    ObservationElement::new(
        "account.signed_out_status",
        "F51",
        Area::Account,
        "rimz accounts (ProviderReport::status) reports logged_out and SidebarProviderPanel::logged_in is false when the provider login is signed out.",
    ),
    ObservationElement::new(
        "account.five_hour_window",
        "F52",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts (ProviderReport::windows) expose the 5-hour RateLimitWindow usage and reset time.",
    ),
    ObservationElement::new(
        "account.weekly_window",
        "F53",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts (ProviderReport::windows) expose the weekly RateLimitWindow usage and reset time.",
    ),
    ObservationElement::new(
        "account.other_duration_windows",
        "F55",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts carry timed RateLimitWindow entries for monthly or other non-standard durations.",
    ),
    ObservationElement::new(
        "account.model_sub_limit",
        "F56",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts expose model-specific sub-limit windows carrying RateLimitWindow::scope.",
    ),
    ObservationElement::new(
        "account.extra_credits",
        "F60",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::extra_credits) and rimz accounts (ProviderReport::extra_credits) show paid extra usage or prepaid credits.",
    ),
    ObservationElement::new(
        "account.gateway_spend_limit",
        "F61",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts show a durationless scoped RateLimitWindow for gateway spend limits apart from quota.",
    ),
    ObservationElement::new(
        "account.weekly_allowance_size",
        "F63",
        Area::Account,
        "rimz accounts (ProviderReport::capacity via resolve_plan_capacity) shows the plan's weekly allowance units and unit.",
    )
    .unsupported_if(ObservationUnsupportedReason::NoPlanCapacities),
    ObservationElement::new(
        "account.lapsed_subscription",
        "F66",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::entitlement) and rimz accounts (ProviderReport::entitlement) report Entitlement::Lapsed separately from signed-out status.",
    ),
    ObservationElement::new(
        "account.credential_change_isolation",
        "F69",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::account_key and SidebarProviderPanel::windows) excludes readings from a prior account_key or before the credential-change floor.",
    ),
    // Asks (24)
    ObservationElement::new(
        "asks.waiting_clears",
        "S64",
        Area::Asks,
        "Projected card status (AgentCard::status) leaves waiting and AgentCard::open_ask becomes none once the native prompt is gone.",
    ),
    ObservationElement::new(
        "asks.permission_waiting",
        "A1",
        Area::Asks,
        "Projected card status (AgentCard::status) becomes waiting when a tool permission ask blocks the turn.",
    )
    .with_check(
        "permission_waiting",
        CheckWitness::Status(AgentStatus::Waiting),
    ),
    ObservationElement::new(
        "asks.shell_permission_listed",
        "A2",
        Area::Asks,
        "A shell-command permission prompt appears in rimz asks (AskJsonView with kind permission) and sets AgentCard::status to waiting.",
    ),
    ObservationElement::new(
        "asks.edit_permission_listed",
        "A3",
        Area::Asks,
        "A file-edit permission prompt appears in rimz asks (AskJsonView with kind permission) and sets AgentCard::status to waiting.",
    ),
    ObservationElement::new(
        "asks.network_permission_listed",
        "A4",
        Area::Asks,
        "A network-access permission prompt appears in rimz asks (AskJsonView with kind permission) and sets AgentCard::status to waiting.",
    ),
    ObservationElement::new(
        "asks.auto_review_settles",
        "A11",
        Area::Asks,
        "Matching AgentContext::permission_settle clears a pending auto-reviewed approval so AgentCard::status leaves waiting without ending the turn.",
    )
    .except(&["claude", "antigravity"])
    .unsupported_if(ObservationUnsupportedReason::NoAutoReviewPermission),
    ObservationElement::new(
        "asks.plan_approval_waiting",
        "A14",
        Area::Asks,
        "A plan-approval prompt sets AgentCard::status to waiting and appears in rimz asks with kind plan_approval.",
    ),
    ObservationElement::new(
        "asks.question_waiting",
        "A17",
        Area::Asks,
        "Projected card status (AgentCard::status) becomes waiting when a user question blocks the turn.",
    )
    .with_check(
        "question_waiting",
        CheckWitness::Status(AgentStatus::Waiting),
    ),
    ObservationElement::new(
        "asks.question_context_shown",
        "A18",
        Area::Asks,
        "rimz asks show (OpenAskDetail::context and questions) presents the full question and preceding assistant message.",
    ),
    ObservationElement::new(
        "asks.question_options_shown",
        "A19",
        Area::Asks,
        "rimz asks show (AskQuestion::options) presents each option's label and description outside the pane.",
    ),
    ObservationElement::new(
        "asks.multi_select_marked",
        "A21",
        Area::Asks,
        "rimz asks show --json (AskQuestionJson::multi_select from AskQuestion::multi_select) marks a multi-select question.",
    ),
    ObservationElement::new(
        "asks.extra_questions_count",
        "A22",
        Area::Asks,
        "Projected card extra-question count (AgentCard::extra_questions) reports the additional questions when several are asked at once.",
    ),
    ObservationElement::new(
        "asks.queued_questions_listed",
        "A23",
        Area::Asks,
        "Projected card queued asks (AgentCard::queued_asks) and rimz asks (delivery async) list non-blocking questions while work continues.",
    ),
    ObservationElement::new(
        "asks.plain_reply_not_ask",
        "A25",
        Area::Asks,
        "A plain final reply settles AgentCard::status to success with AgentCard::open_ask none rather than opening a question.",
    ),
    ObservationElement::new(
        "asks.unrelated_tool_keeps_ask",
        "A45",
        Area::Asks,
        "Projected card status (AgentCard::status) stays waiting with AgentCard::open_ask intact when a tool with a different native_key completes.",
    ),
    ObservationElement::new(
        "asks.pane_answers_recorded",
        "A47",
        Area::Asks,
        "Conversation history (rimz transcript reading TranscriptEntry::answers) records answers given to native prompts in the pane.",
    ),
    ObservationElement::new(
        "asks.error_retires_ask",
        "A50",
        Area::Asks,
        "Projected card status (AgentCard::status) leaves waiting for failed or paused and clears AgentCard::open_ask when a provider error ends the turn.",
    ),
    ObservationElement::new(
        "asks.parked_keeps_ask",
        "A51",
        Area::Asks,
        "Projected card status (AgentCard::status) stays waiting with AgentCard::open_ask intact when a turn parks on background work.",
    ),
    ObservationElement::new(
        "asks.resume_clears_stale_ask",
        "A55",
        Area::Asks,
        "Resuming a session clears any prior native ask so AgentCard::status is idle and AgentCard::open_ask is none.",
    ),
    ObservationElement::new(
        "asks.child_permission_attributed",
        "A57",
        Area::Asks,
        "A child permission sets SidebarSubAgent::status to waiting on the child row and attaches AgentCard::delegated_wait to the parent card.",
    ),
    ObservationElement::new(
        "asks.child_question_ask_id",
        "A58",
        Area::Asks,
        "A child's open question is listed and resolvable in rimz asks by its own OpenAsk::id (AskJsonView::ask_id).",
    ),
    ObservationElement::new(
        "asks.untrusted_folder_guidance",
        "A65",
        Area::Asks,
        "Folder-trust inspection (rimz trust and launcher::trust::preflight from FolderTrust) reports undecided or restricted trust and where to answer.",
    ),
    ObservationElement::new(
        "asks.hook_trust_consent",
        "A67",
        Area::Asks,
        "Untrusted hooks (BirthLoginErr::HooksUntrusted) surface in launcher::trust::preflight_hooks, rimz accounts, and rimz doctor with the consent prompt remedy.",
    )
    .except(&["claude", "antigravity"]),
    ObservationElement::new(
        "asks.detail_free_question_waits",
        "A72",
        Area::Asks,
        "Projected card status (AgentCard::status) becomes waiting on a question AwaitingInput even when AgentCard::ask_detail is none.",
    ),
    // Subagents (22; B10, B21, B30 reach no surface)
    ObservationElement::new(
        "subagents.child_appears_at_start",
        "B1",
        Area::Subagents,
        "Starting a native child adds a SidebarSubAgent entry (provider_native: true) under the parent's AgentCard::sub_agents.",
    ),
    ObservationElement::new(
        "subagents.child_settles_on_stop",
        "B2",
        Area::Subagents,
        "Stopping a native child moves its SidebarSubAgent::status out of running to success or failed.",
    ),
    ObservationElement::new(
        "subagents.interrupted_child_stops",
        "B3",
        Area::Subagents,
        "An interrupted native child leaves SidebarSubAgent::status running rather than staying active on the parent card.",
    ),
    ObservationElement::new(
        "subagents.child_name_or_type",
        "B4",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::name) shows the adapter-reported child name or type rather than a degraded id placeholder.",
    ),
    ObservationElement::new(
        "subagents.child_task_description",
        "B5",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::description) displays the brief or task description the child was asked to run.",
    ),
    ObservationElement::new(
        "subagents.child_model",
        "B6",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::model) displays the child's active model.",
    ),
    ObservationElement::new(
        "subagents.child_effort",
        "B7",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::effort) displays the child's reasoning effort.",
    ),
    ObservationElement::new(
        "subagents.child_own_tokens",
        "B9",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::tokens) reports the child's own window or run tokens separately from the parent card.",
    ),
    ObservationElement::new(
        "subagents.child_lifecycle_states",
        "B12",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::{status, phase, compacting}) reflects working, waiting, compacting, parked, and finished states.",
    ),
    ObservationElement::new(
        "subagents.child_stop_outcome",
        "B13",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::status) distinguishes failed from success according to SubagentStopped::errored.",
    ),
    ObservationElement::new(
        "subagents.child_tool_credit",
        "B18",
        Area::Subagents,
        "Child tool events advance SidebarSubAgent::last_activity and phase on the child without adding to the parent's AgentCard::tool_calls.",
    ),
    ObservationElement::new(
        "subagents.child_compacting_isolated",
        "B20",
        Area::Subagents,
        "Child compaction sets SidebarSubAgent::compacting to true on the child row while leaving the parent's AgentCard::compacting false.",
    ),
    ObservationElement::new(
        "subagents.replayed_turn_deduped",
        "B24",
        Area::Subagents,
        "Spend aggregation (rimz stats and rimz agents show effort via CachedEntry::dedup_key) deduplicates replayed parent turns instead of billing them again as child work.",
    ),
    ObservationElement::new(
        "subagents.child_dollar_cost",
        "B25",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::cost_usd) reports the native child's own cumulative dollar cost.",
    ),
    ObservationElement::new(
        "subagents.parent_parked_on_child",
        "B26",
        Area::Subagents,
        "Parent card projects AgentCard::status running with AgentCard::phase parked when TurnEnded parks on running background work.",
    ),
    ObservationElement::new(
        "subagents.parked_parent_settles",
        "B27",
        Area::Subagents,
        "A parked parent card leaves AgentCard::phase parked to resume active work or settle out of running when background work finishes.",
    ),
    ObservationElement::new(
        "subagents.background_shells_listed",
        "B29",
        Area::Subagents,
        "Projected card background shells (AgentCard::background_shells) list each running command with its label and started_at timestamp.",
    ),
    ObservationElement::new(
        "subagents.background_shell_removed",
        "B31",
        Area::Subagents,
        "Exiting or killed background commands are removed from AgentCard::background_shells on Finished or authoritative Snapshot reports.",
    ),
    ObservationElement::new(
        "subagents.background_script_shown",
        "B35",
        Area::Subagents,
        "Long-running code-mode scripts appear in AgentCard::shown_scripts and yield to AgentCard::open_ask when held by a script ask.",
    ),
    ObservationElement::new(
        "subagents.heading_count_and_cost",
        "B46",
        Area::Subagents,
        "Parent card subagent list (AgentCard::sub_agents) supplies both the heading's child count and summed SidebarSubAgent::cost_usd.",
    ),
    ObservationElement::new(
        "subagents.child_compaction_count",
        "B47",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::compaction_count) increments on each completed child compaction while the child works.",
    ),
    ObservationElement::new(
        "subagents.child_clears_parent_wait",
        "B48",
        Area::Subagents,
        "A child ToolUsed carrying the parent open ask's native_key clears the parent's AgentCard::open_ask and moves AgentCard::status out of waiting.",
    ),
    // Control (1)
    ObservationElement::new(
        "control.interrupt_confirmed",
        "C14",
        Area::Control,
        "Projected card status (AgentCard::status) settles to idle when LifecycleSignal::TurnInterrupted or TurnSettleOutcome::Interrupted confirms an interrupt.",
    ),
];

/// Every action element, derived from [`ActionVariant::ALL`] in canonical order.
pub(super) fn action_elements() -> Vec<ActionElement> {
    ActionVariant::ALL
        .into_iter()
        .map(ActionElement::from_variant)
        .collect()
}

/// Every catalog element in canonical report order (observations, then actions).
pub(super) fn elements() -> Vec<CatalogElement> {
    OBSERVATION_ELEMENTS
        .iter()
        .copied()
        .map(CatalogElement::Observation)
        .chain(action_elements().into_iter().map(CatalogElement::Action))
        .collect()
}

/// Ordered check scenario slugs belonging to the [`USABLE`] elements.
pub(super) fn usable_check_scenarios() -> Vec<&'static str> {
    USABLE
        .iter()
        .filter_map(|usable_id| {
            OBSERVATION_ELEMENTS
                .iter()
                .find(|element| element.id == *usable_id)
                .and_then(|element| element.check.map(|check| check.scenario))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::*;
    use crate::agents::registry::BUILTINS;
    use crate::agents::samples;

    fn is_valid_snake_slug(slug: &str) -> bool {
        if slug.is_empty() || slug.starts_with('_') || slug.ends_with('_') || slug.contains("__") {
            return false;
        }
        let words: Vec<&str> = slug.split('_').collect();
        words.len() <= 4
            && slug
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    }

    fn validate_except_list(kinds: &[&str]) -> Result<(), String> {
        if kinds.is_empty() {
            return Err("except list must not be empty".to_owned());
        }
        let builtins: BTreeSet<&str> = BUILTINS.iter().map(|def| def.spec().kind).collect();
        let mut seen = BTreeSet::new();
        for kind in kinds {
            if !builtins.contains(kind) {
                return Err(format!("unknown built-in kind `{kind}` in except list"));
            }
            if !seen.insert(*kind) {
                return Err(format!("duplicate kind `{kind}` in except list"));
            }
        }
        Ok(())
    }

    #[test]
    fn catalog_integrity_holds() {
        let all = elements();
        let mut seen_ids = BTreeSet::new();
        let mut seen_rows = BTreeSet::new();
        let mut seen_scenarios = BTreeSet::new();
        let mut used_unsupported_reasons = BTreeSet::new();

        let area_ids: BTreeSet<&str> = Area::ALL.into_iter().map(Area::id).collect();
        let family_ids: BTreeSet<&str> = ActionFamily::ALL
            .into_iter()
            .map(ActionFamily::id)
            .collect();
        assert!(
            area_ids.is_disjoint(&family_ids),
            "area ids and action family ids must stay disjoint"
        );

        let corpus_scenarios: BTreeSet<String> = samples::corpus()
            .expect("checked-in sample corpus loads")
            .into_iter()
            .map(|entry| entry.sample.scenario)
            .collect();

        let mut last_area_rank = 0usize;
        for element in &all {
            let id = element.id();
            assert!(seen_ids.insert(id), "duplicate catalog element id `{id}`");
            match *element {
                CatalogElement::Observation(obs) => {
                    let area_rank = Area::ALL
                        .iter()
                        .position(|area| *area == obs.area)
                        .expect("observation area exists in Area::ALL");
                    assert!(
                        area_rank >= last_area_rank,
                        "observation `{id}` area {:?} appears out of Area::ALL order",
                        obs.area
                    );
                    last_area_rank = area_rank;
                    let prefix = format!("{}.", obs.area.id());
                    let slug = id.strip_prefix(&prefix).unwrap_or_else(|| {
                        panic!("observation id `{id}` must start with `{prefix}`")
                    });
                    assert!(
                        is_valid_snake_slug(slug),
                        "observation id `{id}` slug `{slug}` must be snake_case (<= 4 words)"
                    );
                    assert!(
                        !obs.row.trim().is_empty(),
                        "observation `{id}` must carry a worksheet row id"
                    );
                    assert!(
                        seen_rows.insert(obs.row),
                        "duplicate worksheet row id `{}` on `{id}`",
                        obs.row
                    );
                    assert!(
                        !obs.predicate.trim().is_empty(),
                        "observation `{id}` must describe a predicate"
                    );
                    match obs.applicability {
                        Applicability::Always => {}
                        Applicability::Except(kinds) => {
                            validate_except_list(kinds)
                                .unwrap_or_else(|err| panic!("observation `{id}`: {err}"));
                        }
                        Applicability::UnlessNoRequestPath => {
                            panic!(
                                "observation `{id}` must not use `unless_no_request_path` applicability"
                            );
                        }
                    }
                    if let Some(reason) = obs.unsupported_if {
                        used_unsupported_reasons.insert(reason);
                    }
                    if let Some(check) = obs.check {
                        assert_eq!(
                            check.scenario, slug,
                            "check scenario on `{id}` must equal its post-area slug"
                        );
                        assert!(
                            seen_scenarios.insert(check.scenario),
                            "duplicate check scenario `{}`",
                            check.scenario
                        );
                        assert!(
                            corpus_scenarios.contains(check.scenario),
                            "check scenario `{}` on `{id}` must appear in the checked-in corpus",
                            check.scenario
                        );
                    }
                }
                CatalogElement::Action(action) => {
                    let prefix = format!("{}.", action.variant.family().id());
                    assert!(
                        id.starts_with(&prefix),
                        "action id `{id}` must start with `{prefix}`"
                    );
                    assert_eq!(action.applicability, Applicability::UnlessNoRequestPath);
                }
            }
        }

        let mut seen_reason_ids = BTreeSet::new();
        for reason in ObservationUnsupportedReason::ALL {
            let reason_id = reason.id();
            assert!(
                is_valid_snake_slug(reason_id),
                "unsupported reason id `{reason_id}` must be snake_case (<= 4 words)"
            );
            assert!(
                seen_reason_ids.insert(reason_id),
                "duplicate unsupported reason id `{reason_id}`"
            );
            assert!(
                used_unsupported_reasons.contains(&reason),
                "unsupported reason `{reason_id}` is unused in OBSERVATION_ELEMENTS"
            );
        }

        let mut usable_seen = BTreeSet::new();
        let mut usable_checked_observations = 0;
        let mut usable_actions = 0;
        for usable_id in USABLE {
            assert!(
                usable_seen.insert(usable_id),
                "duplicate USABLE id `{usable_id}`"
            );
            let element = all
                .iter()
                .find(|element| element.id() == usable_id)
                .unwrap_or_else(|| panic!("USABLE id `{usable_id}` missing from catalog"));
            match element {
                CatalogElement::Observation(obs) => {
                    assert!(
                        obs.check.is_some(),
                        "USABLE observation `{usable_id}` must carry a check"
                    );
                    usable_checked_observations += 1;
                }
                CatalogElement::Action(_) => {
                    usable_actions += 1;
                }
            }
        }
        assert_eq!(USABLE.len(), 8);
        assert_eq!(usable_checked_observations, 5);
        assert_eq!(usable_actions, 3);
        assert_eq!(
            usable_check_scenarios(),
            vec![
                "turn_starts",
                "turn_ends",
                "permission_waiting",
                "question_waiting",
                "context_fill",
            ]
        );
    }

    #[test]
    fn catalog_serialization_matches_report_contract() {
        let areas: Vec<serde_json::Value> = Area::ALL
            .into_iter()
            .map(|area| serde_json::to_value(area).unwrap())
            .collect();
        assert_eq!(
            areas,
            vec![
                json!("state"),
                json!("live_figures"),
                json!("history"),
                json!("account"),
                json!("asks"),
                json!("subagents"),
                json!("control"),
                json!("launch"),
            ]
        );

        let turn_starts = *OBSERVATION_ELEMENTS
            .iter()
            .find(|element| element.id == "state.turn_starts")
            .expect("state.turn_starts present");
        let checked_status = CatalogElement::Observation(turn_starts);
        assert_eq!(
            serde_json::to_value(checked_status).unwrap(),
            json!({
                "id": "state.turn_starts",
                "row": "S7",
                "area": "state",
                "applicability": "always",
                "kind": "observation",
                "predicate": turn_starts.predicate,
                "check": {
                    "scenario": "turn_starts",
                    "witness": {"status": "running"}
                }
            })
        );

        let context_fill = *OBSERVATION_ELEMENTS
            .iter()
            .find(|element| element.id == "live_figures.context_fill")
            .expect("live_figures.context_fill present");
        let checked_fill = CatalogElement::Observation(context_fill);
        assert_eq!(
            serde_json::to_value(checked_fill).unwrap(),
            json!({
                "id": "live_figures.context_fill",
                "row": "F1",
                "area": "live_figures",
                "applicability": "always",
                "kind": "observation",
                "predicate": context_fill.predicate,
                "check": {
                    "scenario": "context_fill",
                    "witness": {"context_fill_pct": true}
                }
            })
        );

        let auto_review = *OBSERVATION_ELEMENTS
            .iter()
            .find(|element| element.id == "asks.auto_review_settles")
            .expect("asks.auto_review_settles present");
        let unchecked_except = CatalogElement::Observation(auto_review);
        assert_eq!(
            serde_json::to_value(unchecked_except).unwrap(),
            json!({
                "id": "asks.auto_review_settles",
                "row": "A11",
                "area": "asks",
                "applicability": {"except": ["claude", "antigravity"]},
                "kind": "observation",
                "predicate": auto_review.predicate,
                "check": null
            })
        );
        validate_except_list(&["claude", "antigravity"]).expect("valid built-in kinds pass");
        assert!(validate_except_list(&[]).is_err());
        assert!(validate_except_list(&["agy"]).is_err());
        assert!(validate_except_list(&["claude", "claude"]).is_err());

        let action =
            CatalogElement::Action(ActionElement::from_variant(ActionVariant::DeliverSendNow));
        assert_eq!(
            serde_json::to_value(action).unwrap(),
            json!({
                "id": "deliver.send_now",
                "area": "control",
                "applicability": "unless_no_request_path",
                "kind": "action"
            })
        );
    }

    #[test]
    fn check_witness_matches_only_asserted_checkpoint_fields() {
        let running = Checkpoint {
            status: Some(AgentStatus::Running),
            context_fill_pct: None,
        };
        let fill = Checkpoint {
            status: Some(AgentStatus::Running),
            context_fill_pct: Some(10),
        };
        assert!(CheckWitness::Status(AgentStatus::Running).matches(&running));
        assert!(!CheckWitness::Status(AgentStatus::Success).matches(&running));
        assert!(!CheckWitness::ContextFillPct.matches(&running));
        assert!(CheckWitness::ContextFillPct.matches(&fill));
    }
}
