//! Adapter support element catalog for replay verification and reporting.
//!
//! Single home for the catalog's area taxonomy, applicability rules, checked and unchecked
//! observation elements, action elements derived from [`ActionVariant::ALL`], and the ordered
//! `USABLE` element list. Reporting only: no production runtime decision reads this catalog.

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use super::action_report::{ActionFamily, ActionVariant};
use super::definition::{
    AgentSpec, CardValue, ProviderPanelValue, RequestStartRecord, SubAgentValue, ValueClass,
};
use super::lifecycle::{AskKind, SubagentOutcome, TurnPhase};
use super::samples::{
    Checkpoint, CheckpointAccountEntitlement, CheckpointAccountExtraCredits,
    CheckpointAccountStatus, CheckpointAskDelivery, CheckpointAskOwner, CheckpointDelegatedWait,
    CheckpointFolderTrust, CheckpointHookTrust, CheckpointOpenAsk, CheckpointOpenAskEvent,
    CheckpointPlanBody, CheckpointTool, Step,
};
use super::state::{AgentStatus, degraded_subagent_label};
use super::transcript::TranscriptRole;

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
    /// A checkpoint in the scenario asserts one of these projected card [`AgentStatus`] values.
    StatusIn(&'static [AgentStatus]),
    /// A checkpoint in the scenario asserts `context_fill_pct`.
    ContextFillPct,
    /// A checkpoint in the scenario asserts whether the synthetic pane holds a projected card.
    CardPresent(bool),
    /// A checkpoint in the scenario asserts this `agent_row_count`.
    AgentRowCount(usize),
    /// A checkpoint in the scenario asserts a non-provisional `row_id`.
    RowId,
    /// A checkpoint in the scenario asserts `pane_id`.
    PaneId,
    /// A checkpoint in the scenario asserts `first_prompt`.
    FirstPrompt,
    /// A checkpoint in the scenario asserts `prompt`.
    Prompt,
    /// A checkpoint in the scenario asserts `activity_description`.
    ActivityDescription,
    /// A checkpoint in the scenario asserts `turn_error_label`.
    TurnErrorLabel,
    /// A checkpoint in the scenario asserts this projected card [`TurnPhase`].
    Phase(TurnPhase),
    /// A checkpoint in the scenario asserts non-empty `tool_calls` with nonzero counts.
    ToolCalls,
    /// A checkpoint in the scenario asserts `tool_repeat` with `count >= 2`.
    ToolRepeat,
    /// A checkpoint in the scenario asserts this `compacting` flag value.
    Compacting(bool),
    /// A checkpoint in the scenario asserts `compaction_count >= 1`.
    CompactionCount,
    /// A checkpoint in the scenario asserts `model`.
    Model,
    /// A checkpoint in the scenario asserts `effort`.
    Effort,
    /// A checkpoint in the scenario asserts this `thinking_enabled` flag value.
    ThinkingEnabled(bool),
    /// A checkpoint in the scenario asserts this `fast` flag value.
    Fast(bool),
    PermissionMode,
    SessionEndReason,
    RequestRetry,
    /// A checkpoint in the scenario asserts `last_activity_offset_ms` strictly later than the
    /// `offset_ms` of the input before the input the checkpoint follows (never matches with fewer
    /// than two inputs before the checkpoint).
    LastActivityOffsetMs,
    /// A checkpoint in the scenario asserts `registered_at_offset_ms`.
    RegisteredAtOffsetMs,
    /// A checkpoint in the scenario asserts positive `reported_context_window` (`size` and
    /// `capacity`), proving an adapter-reported window rather than descriptor fallback.
    ReportedContextWindow,
    /// A checkpoint in the scenario asserts `compaction_scale` with nonzero `compact_at`, positive
    /// fill, and a compaction-scaled reading that differs from full-window scaling.
    CompactionScale,
    /// A checkpoint in the scenario asserts `post_compaction_estimate` while `compacted_unmeasured`
    /// is true with positive token and basis-point estimates.
    PostCompactionEstimate,
    /// A checkpoint in the scenario asserts nonzero `latest_fresh_input_tokens`.
    LatestFreshInputTokens,
    /// A checkpoint in the scenario asserts nonzero `latest_output_tokens`.
    LatestOutputTokens,
    /// A checkpoint in the scenario asserts nonzero `latest_cache_read_tokens`.
    LatestCacheReadTokens,
    /// A checkpoint in the scenario asserts nonzero `latest_cache_write_tokens`.
    LatestCacheWriteTokens,
    /// A checkpoint in the scenario asserts non-zero `session_usage`.
    SessionUsage,
    /// A checkpoint in the scenario asserts `session_cache_hit_pct` in `1..=100`.
    SessionCacheHitPct,
    /// A checkpoint in the scenario asserts `session_elapsed` with both durations nonzero.
    SessionElapsed,
    /// A checkpoint in the scenario asserts `session_lines_changed` with at least one nonzero side.
    SessionLinesChanged,
    /// One checkpoint in the scenario asserts `status == Running` paired with nonzero
    /// `cost_usd_micros`.
    RunningSessionCost,
    /// One checkpoint in the scenario asserts nonzero `default_context_window` paired with nonzero
    /// `context_fill_pct` before the agent reports a window.
    DefaultWindowFill,
    /// A checkpoint in the scenario asserts `prompt_cache_clock` with a finite `ceiling_secs` and
    /// a `last_request_offset_ms` against the sample clock.
    PromptCacheClock,
    /// A checkpoint in the scenario asserts a non-empty `account_id`.
    AccountId,
    /// A checkpoint in the scenario asserts `account_plan` with non-empty `tier` and `label`.
    AccountPlan,
    /// A checkpoint in the scenario asserts `account_metered` equal to the carried boolean for a
    /// signed-in, decided login.
    AccountMetered(bool),
    /// Ordered checkpoints in the scenario assert an earlier signed-in `account_login`
    /// (`status == LoggedIn`, present panel with `panel_logged_in == true`) followed by a later
    /// signed-out `account_login` (`status == LoggedOut`, present panel with
    /// `panel_logged_in == false`).
    AccountSignedOut,
    /// A checkpoint in the scenario asserts an unscoped 5-hour (`duration_mins == 300`) window
    /// with both usage percentage (`0..=100`) and reset offset in `account_windows`.
    AccountFiveHourWindow,
    /// A checkpoint in the scenario asserts an unscoped weekly (`duration_mins == 10_080`) window
    /// with both usage percentage (`0..=100`) and reset offset in `account_windows`.
    AccountWeeklyWindow,
    /// A checkpoint in the scenario asserts an unscoped timed window with positive duration other
    /// than 5 hours (`300`) or a week (`10_080`), with usage percentage (`0..=100`) and reset
    /// offset in `account_windows`.
    AccountOtherDurationWindow,
    /// A checkpoint in the scenario asserts a model-scoped (`model:<name>` with non-empty label,
    /// never `spend`) window with usage percentage (`0..=100`) and reset offset in
    /// `account_windows`.
    AccountModelSubLimit,
    /// A checkpoint in the scenario asserts provider-backed `account_extra_credits` carrying a
    /// used or remaining micro-USD amount or `unlimited`, never `disabled` or a bare ceiling.
    AccountExtraCredits,
    /// A checkpoint in the scenario asserts a durationless window in the spend scope (`id ==
    /// "spend"`, `label == "$"`) with known usage percentage (`0..=100`) in `account_windows`.
    AccountGatewaySpendLimit,
    /// A checkpoint in the scenario asserts `account_capacity` with non-empty `key` and `unit`
    /// and positive `units`.
    AccountCapacity,
    /// One checkpoint in the scenario asserts `account_entitlement == Lapsed` paired with
    /// `account_login` showing a signed-in login and a present panel with `panel_logged_in ==
    /// true`.
    AccountLapsedSubscription,
    /// Ordered checkpoints in the scenario switch to a distinct positive `account_key_ordinal`
    /// where no later distinct-key checkpoint carries any unexpired earlier window reading and at
    /// least one distinct-key pair leaves an unexpired earlier window's `(duration_mins, scope)`
    /// slot empty on the later checkpoint, proving exclusion rather than overwrite.
    AccountCredentialSwitch,
    /// A checkpoint in the scenario asserts `history_effort` with nonzero `display_total`.
    HistoryEffortTokens,
    /// A checkpoint in the scenario asserts a non-empty relative `history_transcript_path`.
    HistoryTranscriptPath,
    /// A checkpoint in the scenario asserts `history_messages` containing at least one readable
    /// user message and at least one readable assistant message.
    HistoryReadableMessages,
    /// One checkpoint in the scenario asserts `history_outside_rimz == true` paired with nonzero
    /// `history_stats` spend and sessions.
    HistoryOutsideRimzSpend,
    /// One checkpoint in the scenario asserts nonzero `history_workspace_stats` paired with
    /// strictly larger fleet `history_stats`, proving origin scoping separated in-scope from
    /// out-of-scope sessions.
    HistoryWorkspaceSpend,
    /// A checkpoint in the scenario asserts `history_stats` with nonzero fresh input
    /// (`input > cache_write`) and nonzero `output`.
    HistoryInputOutput,
    /// A checkpoint in the scenario asserts `history_stats` with nonzero `cache_read` and a
    /// positive `cache_hit_pct` (`1..=100`).
    HistoryCacheReads,
    /// One checkpoint in the scenario asserts nonzero `cache_write` and positive priced
    /// `cache_write_usd_micros` in both `history_stats` and `history_effort`.
    HistoryCacheWrites,
    /// A checkpoint in the scenario asserts `history_models` containing a non-empty model id with
    /// positive `usd_micros`.
    HistoryModelSpendDollars,
    /// A checkpoint in the scenario asserts `history_fast_pricing` with both fast and standard
    /// entries where fast billed dollars strictly exceed standard pricing of the same tokens.
    HistoryFastModePricing,
    /// A checkpoint in the scenario asserts `history_spend_dedup` where counted entries and tokens
    /// are positive and strictly below raw parsed entries and tokens.
    HistorySpendDedup,
    /// A checkpoint in the scenario asserts `history_subagent_spend` with nonzero counted subagent
    /// entries/tokens in `walk_local` paired with nonzero subagent effort in
    /// `slot_effort_breakdown`.
    HistorySubagentSpend,
    /// One checkpoint in the scenario asserts nonzero `tool_calls` and named tool counts summing
    /// to `tool_calls` across `history_stats`, a named `history_models` row, and a named
    /// `history_providers` row.
    HistoryStatsToolCounts,
    /// One checkpoint in the scenario asserts positive `tokens_per_sec` on both a named
    /// `history_models` row and a named `history_providers` row.
    HistoryModelTokensPerSec,
    /// An ordered pair of checkpoints: an earlier checkpoint asserts `status: waiting` with a
    /// present `open_ask` (`ordinal >= 1`), and a later checkpoint asserts a non-waiting `status`,
    /// `open_ask: absent`, a retired `open_ask_event`, and `retired_ask_ordinal` matching that
    /// earlier waited ask's ordinal.
    WaitingAskCleared,
    /// A single checkpoint asserts `status: waiting` together with a listed blocking ask of this
    /// [`AskKind`] (`ordinal >= 1`).
    WaitingWithListedBlockingAsk(AskKind),
    /// A single checkpoint asserts a present question `open_ask` (`ordinal >= 1`) together with
    /// `extra_questions >= 1`.
    QuestionExtraCount,
    /// A single checkpoint asserts `status: running`, non-empty `queued_asks` (each with
    /// `ordinal >= 1` and non-empty `detail`), and every queued ask listed in `listed_asks` with
    /// `delivery: async`, `kind: question`, and matching ordinal and detail.
    RunningWithQueuedAsks,
    /// A single checkpoint asserts `status: success` together with `open_ask: absent`.
    SuccessWithoutOpenAsk,
    /// A single checkpoint asserts `status: waiting`, a present `open_ask` (`ordinal >= 1`), and
    /// `open_ask_event: kept_unrelated_tool` (a kept `ToolUsed` for another tool left this keyed
    /// ask intact).
    WaitingAskKeptAfterUnrelatedTool,
    /// A single checkpoint asserts a `status` in the allowed set, `open_ask: absent`, and
    /// `open_ask_event: retired_error_turn_end`.
    AskRetiredByErrorWithStatusIn(&'static [AgentStatus]),
    /// A single checkpoint asserts `status: idle`, `open_ask: absent`, and
    /// `open_ask_event: retired_resume`.
    AskRetiredByResume,
    /// A single checkpoint asserts `status: waiting`, a present `open_ask` (`ordinal >= 1`), and
    /// `open_ask_event: kept_parked_turn_end`.
    WaitingAskKeptAfterParkedTurnEnd,
    /// A single checkpoint asserts `status: waiting`, a present question `open_ask`
    /// (`ordinal >= 1`), and `ask_detail_present: false`.
    WaitingDetailFreeQuestion,
    /// A single checkpoint asserts a listed question ask (`ordinal >= 1`, `kind: question`) with a
    /// non-empty preceding-assistant `context` and a non-empty question text, both joined from the
    /// RimZ transcript (never satisfied by the synthetic fallback).
    ListedQuestionWithContext,
    /// A single checkpoint asserts a listed question ask (`ordinal >= 1`, `kind: question`) with
    /// at least one option carrying both a non-empty `label` and a non-empty `description`.
    ListedQuestionWithDescribedOption,
    /// A single checkpoint asserts a listed question ask (`ordinal >= 1`, `kind: question`) with
    /// at least one question marked `multi_select: true`.
    ListedQuestionMultiSelect,
    /// A single checkpoint asserts a non-empty answer recorded in the RimZ transcript
    /// (`recorded_answers`) for an ask opened earlier in the replay (`ask_ordinal >= 1`).
    RecordedAskAnswer,
    /// A single checkpoint asserts `status: running` (out of waiting without ending the turn) and
    /// `permission_settled: true` (`AgentState::permission_settled`, proof matched to the current
    /// open permission ask).
    AutoReviewPermissionSettled,
    /// A single checkpoint asserts `folder_trust` is `undecided` or `restricted` with a non-empty
    /// `answer_location`.
    UntrustedFolderGuidance,
    /// A single checkpoint asserts `hook_trust` is `hooks_untrusted` with non-empty `hooks`,
    /// `fix`, and consent `choice` remedy.
    HooksUntrustedWithRemedy,
    /// A single checkpoint asserts a provider-native child in `sub_agents` with `status` in
    /// `{success, failed}`.
    NativeChildSettled,
    /// A single checkpoint asserts a provider-native child in `sub_agents` whose `name` is
    /// non-empty and differs from [`degraded_subagent_label`] for its `id`.
    NativeChildNamed,
    /// A single checkpoint asserts a provider-native child in `sub_agents` with a non-empty
    /// `model`.
    NativeChildModel,
    /// A single checkpoint asserts a provider-native child in `sub_agents` with a non-empty
    /// `effort`.
    NativeChildEffort,
    /// A single checkpoint asserts a provider-native child in `sub_agents` with nonzero `tokens`.
    NativeChildTokens,
    /// A single checkpoint asserts a provider-native child in `sub_agents` actively working
    /// (`status: running`, `compacting: false`, `phase` in `{reasoning, acting}`).
    NativeChildWorking,
    /// A single checkpoint asserts a provider-native child in `sub_agents` with `compacting: true`.
    NativeChildCompacting,
    /// A single checkpoint asserts a provider-native child in `sub_agents` parked on background
    /// work (`status: running`, `phase: parked`, `compacting: false`).
    NativeChildParked,
    /// A single checkpoint asserts a provider-native child in `sub_agents` with this exact
    /// [`AgentStatus`].
    NativeChildStatus(AgentStatus),
    NativeChildOutcome(SubagentOutcome),
    /// A single checkpoint asserts a provider-native child advancing `last_activity_offset_ms`
    /// past `prior_input_offset_ms` while running in `{reasoning, acting}`, nonzero
    /// `child_tool_calls`, and parent `tool_calls` asserted without counting at least one child
    /// tool.
    NativeChildToolActivity,
    /// A single checkpoint asserts a provider-native child with `compacting: true` while parent
    /// `compacting` is `false`.
    NativeChildCompactingIsolated,
    /// A single checkpoint asserts a provider-native child with `status: running` and
    /// `compaction_count >= 1`.
    NativeChildCompactionCount,
    /// A single checkpoint asserts parent `status: running` with `phase: parked`.
    ParentParkedRunning,
    /// A single checkpoint asserts parent `phase != parked` and `parent_left_parked: true` on the
    /// edge leaving Parked once background children, shells, and scripts empty (either a
    /// `<task-notification>` `TurnStarted` or a non-excluded leaving edge, never `AwaitingInput`).
    ParentLeftParked,
    /// A single checkpoint asserts a listed entry in `background_shells` with a non-empty `label`
    /// and its `started_at_offset_ms`.
    BackgroundShellListed,
    /// A single checkpoint asserts `background_shells: []` with
    /// `background_shell_removed_by_report: true` (removed by a `Finished` or authoritative
    /// `Snapshot` report).
    BackgroundShellRemoved,
    /// A single checkpoint asserts at least one entry in `shown_scripts` with a non-empty `label`
    /// and its `started_at_offset_ms`.
    BackgroundScriptShown,
    /// A single checkpoint asserts `status: waiting`, a present `open_ask` (`ordinal >= 1`),
    /// `shown_scripts: []`, and `yielding_scripts >= 1`.
    BackgroundScriptYieldsToOpenAsk,
    /// A single checkpoint asserts `delegated_wait: present` naming a provider-native child in
    /// `sub_agents` whose `status` is `waiting`, together with a child-owned permission entry in
    /// `listed_asks` for that same `child_id` (`ordinal >= 1`, `kind: permission`).
    ChildWaitingDelegated,
    /// A single checkpoint asserts a listed question ask in `listed_asks` owned by a child
    /// (`owner: { scope: "child", child_id }`, `ordinal >= 1`, `kind: question`).
    ChildQuestionListed,
    /// A single checkpoint asserts parent `status != waiting`, `open_ask: absent`,
    /// `open_ask_event: retired_subagent_ask_answered`, and a provider-native child present in
    /// `sub_agents`.
    ParentWaitClearedByChild,
    /// A single checkpoint asserts non-empty `interrupted_native_children` matching a
    /// provider-native child in `sub_agents` whose `status` is neither `running` nor `waiting`.
    InterruptedNativeChildStopped,
    /// A single checkpoint asserts a provider-native child in `sub_agents` with a non-empty
    /// `description`.
    NativeChildDescription,
    /// A single checkpoint asserts `subagent_turn_dedup` proving both `rimz stats` and `rimz
    /// agents show` effort deduplicated a replayed parent turn out of companion child / sidechain
    /// work (strict token and priced-dollar reduction) while retaining positive parent and child
    /// own spend.
    SubagentTurnDedup,
    /// A single checkpoint asserts a provider-native child in `sub_agents` with nonzero
    /// `cost_micro_usd`.
    NativeChildCost,
    /// A single checkpoint asserts `subagent_heading` with `count >= 1` paired with nonzero summed
    /// `cost_micro_usd`.
    SubagentHeadingCountAndCost,
    /// A single checkpoint asserts `status: idle` with `turn_interrupted: true`, proving the
    /// current started turn settled via an interrupt rather than a startup or resume reset.
    IdleAfterTurnInterrupted,
    CurrentTool,
    PermissionTool,
    PlanBody,
}

impl CheckWitness {
    /// Whether `checkpoint` asserts this witness.
    ///
    /// `prior_input_offset_ms` is the `offset_ms` of the input before the input `checkpoint`
    /// follows (`None` when fewer than two inputs precede `checkpoint`).
    pub(super) fn matches(
        self,
        checkpoint: &Checkpoint,
        prior_input_offset_ms: Option<u32>,
    ) -> bool {
        match self {
            Self::Status(expected) => checkpoint.status == Some(expected),
            Self::StatusIn(allowed) => checkpoint
                .status
                .is_some_and(|status| allowed.contains(&status)),
            Self::ContextFillPct => checkpoint.context_fill_pct.is_some(),
            Self::CardPresent(expected) => checkpoint.card_present == Some(expected),
            Self::AgentRowCount(expected) => checkpoint.agent_row_count == Some(expected),
            Self::RowId => checkpoint.row_id.is_some(),
            Self::PaneId => checkpoint.pane_id.is_some(),
            Self::FirstPrompt => checkpoint.first_prompt.is_some(),
            Self::Prompt => checkpoint.prompt.is_some(),
            Self::ActivityDescription => checkpoint.activity_description.is_some(),
            Self::TurnErrorLabel => checkpoint.turn_error_label.is_some(),
            Self::Phase(expected) => checkpoint.phase == Some(expected),
            Self::ToolCalls => checkpoint
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty() && calls.values().all(|&count| count > 0)),
            Self::ToolRepeat => checkpoint
                .tool_repeat
                .as_ref()
                .is_some_and(|repeat| repeat.count >= 2),
            Self::Compacting(expected) => checkpoint.compacting == Some(expected),
            Self::CompactionCount => checkpoint.compaction_count.is_some_and(|count| count >= 1),
            Self::Model => checkpoint.model.is_some(),
            Self::Effort => checkpoint.effort.is_some(),
            Self::ThinkingEnabled(expected) => checkpoint.thinking_enabled == Some(expected),
            Self::Fast(expected) => checkpoint.fast == Some(expected),
            Self::PermissionMode => checkpoint.permission_mode.is_some(),
            Self::SessionEndReason => checkpoint.session_end_reason.is_some(),
            Self::RequestRetry => checkpoint.request_retry.is_some(),
            Self::LastActivityOffsetMs => checkpoint
                .last_activity_offset_ms
                .zip(prior_input_offset_ms)
                .is_some_and(|(actual, prior)| actual > i64::from(prior)),
            Self::RegisteredAtOffsetMs => checkpoint.registered_at_offset_ms.is_some(),
            Self::ReportedContextWindow => checkpoint
                .reported_context_window
                .is_some_and(|window| window.size > 0 && window.capacity > 0),
            Self::CompactionScale => checkpoint.compaction_scale.is_some_and(|scale| {
                scale.compact_at > 0
                    && (scale.percent > 0 || scale.precise_percent_bps.is_some_and(|bps| bps > 0))
                    && (scale.percent != scale.window_percent
                        || scale
                            .precise_percent_bps
                            .zip(scale.window_precise_percent_bps)
                            .is_some_and(|(compaction, window)| compaction != window))
            }),
            Self::PostCompactionEstimate => {
                checkpoint.post_compaction_estimate.is_some_and(|est| {
                    est.compacted_unmeasured
                        && est.total_tokens > 0
                        && est.estimated_percent_bps > 0
                })
            }
            Self::LatestFreshInputTokens => checkpoint
                .latest_fresh_input_tokens
                .is_some_and(|tokens| tokens > 0),
            Self::LatestOutputTokens => checkpoint
                .latest_output_tokens
                .is_some_and(|tokens| tokens > 0),
            Self::LatestCacheReadTokens => checkpoint
                .latest_cache_read_tokens
                .is_some_and(|tokens| tokens > 0),
            Self::LatestCacheWriteTokens => checkpoint
                .latest_cache_write_tokens
                .is_some_and(|tokens| tokens > 0),
            Self::SessionUsage => checkpoint
                .session_usage
                .is_some_and(|usage| !usage.is_zero()),
            Self::SessionCacheHitPct => checkpoint
                .session_cache_hit_pct
                .is_some_and(|pct| (1..=100).contains(&pct)),
            Self::SessionElapsed => checkpoint
                .session_elapsed
                .is_some_and(|e| e.total_duration_ms > 0 && e.total_api_duration_ms > 0),
            Self::SessionLinesChanged => checkpoint
                .session_lines_changed
                .is_some_and(|l| l.total_lines_added > 0 || l.total_lines_removed > 0),
            Self::RunningSessionCost => {
                checkpoint.status == Some(AgentStatus::Running)
                    && checkpoint.cost_usd_micros.is_some_and(|micros| micros > 0)
            }
            Self::DefaultWindowFill => {
                checkpoint
                    .default_context_window
                    .is_some_and(|window| window > 0)
                    && checkpoint.context_fill_pct.is_some_and(|pct| pct > 0)
            }
            Self::PromptCacheClock => checkpoint.prompt_cache_clock.is_some_and(|clock| {
                clock.ceiling_secs > 0
                    && clock.ceiling_secs < u32::MAX
                    && clock.last_request_offset_ms.is_some()
            }),
            Self::AccountMetered(expected) => checkpoint.account_metered == Some(expected),
            Self::AccountSignedOut => false,
            Self::AccountOtherDurationWindow => {
                checkpoint.account_windows.as_ref().is_some_and(|ws| {
                    ws.iter().any(|w| {
                        w.scope.is_none()
                            && w.duration_mins
                                .is_some_and(|mins| mins > 0 && mins != 300 && mins != 10_080)
                            && w.used_percentage.is_some_and(|pct| pct <= 100)
                            && w.resets_at_offset_ms.is_some()
                    })
                })
            }
            Self::AccountModelSubLimit => checkpoint.account_windows.as_ref().is_some_and(|ws| {
                ws.iter().any(|w| {
                    w.scope.as_ref().is_some_and(|scope| {
                        scope.id != "spend"
                            && scope
                                .id
                                .strip_prefix("model:")
                                .is_some_and(|model| !model.trim().is_empty())
                            && !scope.label.trim().is_empty()
                    }) && w.used_percentage.is_some_and(|pct| pct <= 100)
                        && w.resets_at_offset_ms.is_some()
                })
            }),
            Self::AccountExtraCredits => {
                checkpoint
                    .account_extra_credits
                    .is_some_and(|credits| match credits {
                        CheckpointAccountExtraCredits::Disabled => false,
                        CheckpointAccountExtraCredits::Unlimited => true,
                        CheckpointAccountExtraCredits::Known {
                            used_usd_micros,
                            remaining_usd_micros,
                            ..
                        } => used_usd_micros.is_some() || remaining_usd_micros.is_some(),
                    })
            }
            Self::AccountGatewaySpendLimit => {
                checkpoint.account_windows.as_ref().is_some_and(|ws| {
                    ws.iter().any(|w| {
                        w.duration_mins.is_none()
                            && w.scope
                                .as_ref()
                                .is_some_and(|scope| scope.id == "spend" && scope.label == "$")
                            && w.used_percentage.is_some_and(|pct| pct <= 100)
                    })
                })
            }
            Self::AccountLapsedSubscription => {
                checkpoint.account_entitlement == Some(CheckpointAccountEntitlement::Lapsed)
                    && checkpoint.account_login.is_some_and(|login| {
                        login.status == CheckpointAccountStatus::LoggedIn
                            && login.panel_present
                            && login.panel_logged_in
                    })
            }
            Self::AccountCredentialSwitch => false,
            Self::AccountId => checkpoint
                .account_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty()),
            Self::AccountPlan => checkpoint
                .account_plan
                .as_ref()
                .is_some_and(|plan| !plan.tier.trim().is_empty() && !plan.label.trim().is_empty()),
            Self::AccountFiveHourWindow => checkpoint.account_windows.as_ref().is_some_and(|ws| {
                ws.iter().any(|w| {
                    w.duration_mins == Some(300)
                        && w.scope.is_none()
                        && w.used_percentage.is_some_and(|pct| pct <= 100)
                        && w.resets_at_offset_ms.is_some()
                })
            }),
            Self::AccountWeeklyWindow => checkpoint.account_windows.as_ref().is_some_and(|ws| {
                ws.iter().any(|w| {
                    w.duration_mins == Some(10_080)
                        && w.scope.is_none()
                        && w.used_percentage.is_some_and(|pct| pct <= 100)
                        && w.resets_at_offset_ms.is_some()
                })
            }),
            Self::AccountCapacity => checkpoint.account_capacity.as_ref().is_some_and(|cap| {
                !cap.key.trim().is_empty() && cap.units > 0 && !cap.unit.trim().is_empty()
            }),
            Self::HistoryEffortTokens => checkpoint.history_effort.is_some_and(|effort| {
                effort.display_total > 0
                    && effort.display_total
                        == effort
                            .input
                            .saturating_add(effort.output)
                            .saturating_add(effort.cache_write)
                            .saturating_add(effort.cache_read)
            }),
            Self::HistoryTranscriptPath => checkpoint
                .history_transcript_path
                .as_deref()
                .is_some_and(|path| !path.trim().is_empty()),
            Self::HistoryReadableMessages => {
                checkpoint
                    .history_messages
                    .as_deref()
                    .is_some_and(|messages| {
                        messages.iter().any(|msg| {
                            msg.role == TranscriptRole::User && !msg.text.trim().is_empty()
                        }) && messages.iter().any(|msg| {
                            msg.role == TranscriptRole::Assistant && !msg.text.trim().is_empty()
                        })
                    })
            }
            Self::HistoryOutsideRimzSpend => {
                checkpoint.history_outside_rimz == Some(true)
                    && checkpoint
                        .history_stats
                        .as_ref()
                        .is_some_and(|stats| stats.sessions > 0 && stats.has_spend())
            }
            Self::HistoryWorkspaceSpend => checkpoint
                .history_workspace_stats
                .as_ref()
                .zip(checkpoint.history_stats.as_ref())
                .is_some_and(|(workspace, fleet)| {
                    workspace.sessions > 0
                        && workspace.has_spend()
                        && fleet.sessions > workspace.sessions
                        && (fleet.display_tokens() > workspace.display_tokens()
                            || fleet.usd_micros > workspace.usd_micros)
                }),
            Self::HistoryInputOutput => checkpoint
                .history_stats
                .as_ref()
                .is_some_and(|stats| stats.input > stats.cache_write && stats.output > 0),
            Self::HistoryCacheReads => checkpoint.history_stats.as_ref().is_some_and(|stats| {
                stats.cache_read > 0
                    && stats
                        .cache_hit_pct
                        .is_some_and(|pct| (1..=100).contains(&pct))
            }),
            Self::HistoryCacheWrites => {
                checkpoint
                    .history_stats
                    .as_ref()
                    .is_some_and(|stats| stats.cache_write > 0 && stats.cache_write_usd_micros > 0)
                    && checkpoint.history_effort.is_some_and(|effort| {
                        effort.cache_write > 0 && effort.cache_write_usd_micros > 0
                    })
            }
            Self::HistoryModelSpendDollars => {
                checkpoint.history_models.as_ref().is_some_and(|models| {
                    models
                        .iter()
                        .any(|(id, row)| !id.trim().is_empty() && row.usd_micros > 0)
                })
            }
            Self::HistoryFastModePricing => checkpoint.history_fast_pricing.is_some_and(|fast| {
                fast.fast_entries > 0
                    && fast.standard_entries > 0
                    && fast.fast_as_standard_usd_micros > 0
                    && fast.fast_usd_micros > fast.fast_as_standard_usd_micros
                    && fast.standard_usd_micros > 0
            }),
            Self::HistorySpendDedup => checkpoint.history_spend_dedup.is_some_and(|dedup| {
                dedup.counted_entries > 0
                    && dedup.raw_entries > dedup.counted_entries
                    && dedup.counted_tokens > 0
                    && dedup.raw_tokens > dedup.counted_tokens
            }),
            Self::HistorySubagentSpend => {
                checkpoint.history_subagent_spend.is_some_and(|subagent| {
                    subagent.stats_entries > 0
                        && subagent.stats_tokens > 0
                        && subagent.effort_subagents > 0
                        && subagent.effort_tokens > 0
                })
            }
            Self::HistoryStatsToolCounts => {
                checkpoint
                    .history_stats
                    .as_ref()
                    .is_some_and(|stats| has_valid_tool_counts(stats.tool_calls, &stats.tools))
                    && checkpoint.history_models.as_ref().is_some_and(|models| {
                        models.iter().any(|(id, row)| {
                            !id.trim().is_empty()
                                && has_valid_tool_counts(row.tool_calls, &row.tools)
                        })
                    })
                    && checkpoint
                        .history_providers
                        .as_ref()
                        .is_some_and(|providers| {
                            providers.iter().any(|(kind, row)| {
                                !kind.trim().is_empty()
                                    && has_valid_tool_counts(row.tool_calls, &row.tools)
                            })
                        })
            }
            Self::HistoryModelTokensPerSec => {
                checkpoint.history_models.as_ref().is_some_and(|models| {
                    models.iter().any(|(id, row)| {
                        !id.trim().is_empty() && row.tokens_per_sec.is_some_and(|rate| rate > 0)
                    })
                }) && checkpoint
                    .history_providers
                    .as_ref()
                    .is_some_and(|providers| {
                        providers.iter().any(|(kind, row)| {
                            !kind.trim().is_empty()
                                && row.tokens_per_sec.is_some_and(|rate| rate > 0)
                        })
                    })
            }
            Self::WaitingAskCleared => false,
            Self::WaitingWithListedBlockingAsk(expected) => {
                checkpoint.status == Some(AgentStatus::Waiting)
                    && checkpoint.listed_asks.as_ref().is_some_and(|asks| {
                        asks.iter().any(|ask| {
                            ask.owner.is_parent()
                                && ask.ordinal >= 1
                                && ask.kind == expected
                                && ask.delivery == CheckpointAskDelivery::Blocking
                        })
                    })
            }
            Self::QuestionExtraCount => {
                matches!(
                    checkpoint.open_ask,
                    Some(CheckpointOpenAsk::Present {
                        kind: AskKind::Question,
                        ordinal,
                    }) if ordinal >= 1
                ) && checkpoint.extra_questions.is_some_and(|extra| extra >= 1)
            }
            Self::RunningWithQueuedAsks => {
                checkpoint.status == Some(AgentStatus::Running)
                    && checkpoint
                        .queued_asks
                        .as_ref()
                        .zip(checkpoint.listed_asks.as_ref())
                        .is_some_and(|(queued, listed)| {
                            !queued.is_empty()
                                && queued.iter().all(|item| {
                                    item.ordinal >= 1
                                        && !item.detail.trim().is_empty()
                                        && listed.iter().any(|listed_ask| {
                                            listed_ask.owner.is_parent()
                                                && listed_ask.ordinal == item.ordinal
                                                && listed_ask.delivery
                                                    == CheckpointAskDelivery::Async
                                                && listed_ask.kind == AskKind::Question
                                                && listed_ask.detail.as_deref()
                                                    == Some(item.detail.as_str())
                                        })
                                })
                        })
            }
            Self::SuccessWithoutOpenAsk => {
                checkpoint.status == Some(AgentStatus::Success)
                    && matches!(checkpoint.open_ask, Some(CheckpointOpenAsk::Absent))
            }
            Self::WaitingAskKeptAfterUnrelatedTool => {
                checkpoint.status == Some(AgentStatus::Waiting)
                    && matches!(
                        checkpoint.open_ask,
                        Some(CheckpointOpenAsk::Present { ordinal, .. }) if ordinal >= 1
                    )
                    && checkpoint.open_ask_event == Some(CheckpointOpenAskEvent::KeptUnrelatedTool)
            }
            Self::AskRetiredByErrorWithStatusIn(allowed) => {
                checkpoint
                    .status
                    .is_some_and(|status| allowed.contains(&status))
                    && matches!(checkpoint.open_ask, Some(CheckpointOpenAsk::Absent))
                    && checkpoint.open_ask_event
                        == Some(CheckpointOpenAskEvent::RetiredErrorTurnEnd)
            }
            Self::AskRetiredByResume => {
                checkpoint.status == Some(AgentStatus::Idle)
                    && matches!(checkpoint.open_ask, Some(CheckpointOpenAsk::Absent))
                    && checkpoint.open_ask_event == Some(CheckpointOpenAskEvent::RetiredResume)
            }
            Self::WaitingAskKeptAfterParkedTurnEnd => {
                checkpoint.status == Some(AgentStatus::Waiting)
                    && matches!(
                        checkpoint.open_ask,
                        Some(CheckpointOpenAsk::Present { ordinal, .. }) if ordinal >= 1
                    )
                    && checkpoint.open_ask_event == Some(CheckpointOpenAskEvent::KeptParkedTurnEnd)
            }
            Self::WaitingDetailFreeQuestion => {
                checkpoint.status == Some(AgentStatus::Waiting)
                    && matches!(
                        checkpoint.open_ask,
                        Some(CheckpointOpenAsk::Present {
                            kind: AskKind::Question,
                            ordinal,
                        }) if ordinal >= 1
                    )
                    && checkpoint.ask_detail_present == Some(false)
            }
            Self::ListedQuestionWithContext => {
                checkpoint.listed_asks.as_ref().is_some_and(|asks| {
                    asks.iter().any(|ask| {
                        ask.ordinal >= 1
                            && ask.kind == AskKind::Question
                            && ask
                                .context
                                .as_deref()
                                .is_some_and(|text| !text.trim().is_empty())
                            && ask.questions.as_ref().is_some_and(|questions| {
                                questions
                                    .iter()
                                    .any(|question| !question.question.trim().is_empty())
                            })
                    })
                })
            }
            Self::ListedQuestionWithDescribedOption => {
                checkpoint.listed_asks.as_ref().is_some_and(|asks| {
                    asks.iter().any(|ask| {
                        ask.ordinal >= 1
                            && ask.kind == AskKind::Question
                            && ask.questions.as_ref().is_some_and(|questions| {
                                questions.iter().any(|question| {
                                    question.options.iter().any(|option| {
                                        !option.label.trim().is_empty()
                                            && option
                                                .description
                                                .as_deref()
                                                .is_some_and(|desc| !desc.trim().is_empty())
                                    })
                                })
                            })
                    })
                })
            }
            Self::ListedQuestionMultiSelect => {
                checkpoint.listed_asks.as_ref().is_some_and(|asks| {
                    asks.iter().any(|ask| {
                        ask.ordinal >= 1
                            && ask.kind == AskKind::Question
                            && ask.questions.as_ref().is_some_and(|questions| {
                                questions.iter().any(|question| question.multi_select)
                            })
                    })
                })
            }
            Self::RecordedAskAnswer => {
                checkpoint
                    .recorded_answers
                    .as_ref()
                    .is_some_and(|recorded| {
                        recorded.iter().any(|entry| {
                            entry.ask_ordinal >= 1
                                && entry.answers.iter().any(|answer| {
                                    answer.chosen.iter().any(|choice| !choice.trim().is_empty())
                                        || answer
                                            .note
                                            .as_deref()
                                            .is_some_and(|note| !note.trim().is_empty())
                                })
                        })
                    })
            }
            Self::AutoReviewPermissionSettled => {
                checkpoint.status == Some(AgentStatus::Running)
                    && checkpoint.permission_settled == Some(true)
            }
            Self::UntrustedFolderGuidance => matches!(
                checkpoint.folder_trust,
                Some(
                    CheckpointFolderTrust::Restricted {
                        ref answer_location,
                    } | CheckpointFolderTrust::Undecided {
                        ref answer_location,
                    }
                ) if !answer_location.trim().is_empty()
            ),
            Self::HooksUntrustedWithRemedy => matches!(
                checkpoint.hook_trust,
                Some(CheckpointHookTrust::HooksUntrusted {
                    ref hooks,
                    ref fix,
                    choice: Some(ref choice),
                }) if !hooks.trim().is_empty() && !fix.trim().is_empty() && !choice.trim().is_empty()
            ),
            Self::NativeChildSettled => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children.iter().any(|child| {
                    child.provider_native
                        && matches!(child.status, AgentStatus::Success | AgentStatus::Failed)
                })
            }),
            Self::NativeChildNamed => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children.iter().any(|child| {
                    child.provider_native
                        && !child.name.trim().is_empty()
                        && child.name != degraded_subagent_label(&child.id)
                })
            }),
            Self::NativeChildModel => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children.iter().any(|child| {
                    child.provider_native
                        && child
                            .model
                            .as_deref()
                            .is_some_and(|model| !model.trim().is_empty())
                })
            }),
            Self::NativeChildEffort => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children.iter().any(|child| {
                    child.provider_native
                        && child
                            .effort
                            .as_deref()
                            .is_some_and(|effort| !effort.trim().is_empty())
                })
            }),
            Self::NativeChildTokens => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children.iter().any(|child| {
                    child.provider_native && child.tokens.is_some_and(|tokens| tokens.count() > 0)
                })
            }),
            Self::NativeChildWorking => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children.iter().any(|child| {
                    child.provider_native
                        && child.status == AgentStatus::Running
                        && !child.compacting
                        && matches!(child.phase, TurnPhase::Reasoning | TurnPhase::Acting)
                })
            }),
            Self::NativeChildCompacting => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children
                    .iter()
                    .any(|child| child.provider_native && child.compacting)
            }),
            Self::NativeChildParked => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children.iter().any(|child| {
                    child.provider_native
                        && child.status == AgentStatus::Running
                        && child.phase == TurnPhase::Parked
                        && !child.compacting
                })
            }),
            Self::NativeChildStatus(expected) => {
                checkpoint.sub_agents.as_ref().is_some_and(|children| {
                    children
                        .iter()
                        .any(|child| child.provider_native && child.status == expected)
                })
            }
            Self::NativeChildToolActivity => {
                let Some(parent_calls) = checkpoint.tool_calls.as_ref() else {
                    return false;
                };
                let Some(child_calls) = checkpoint.child_tool_calls.as_ref() else {
                    return false;
                };
                let child_tool_isolated = !child_calls.is_empty()
                    && child_calls.values().all(|&count| count > 0)
                    && child_calls
                        .keys()
                        .any(|tool| !parent_calls.contains_key(tool));
                child_tool_isolated
                    && checkpoint.sub_agents.as_ref().is_some_and(|children| {
                        children.iter().any(|child| {
                            child.provider_native
                                && child.status == AgentStatus::Running
                                && matches!(child.phase, TurnPhase::Reasoning | TurnPhase::Acting)
                                && child
                                    .last_activity_offset_ms
                                    .zip(prior_input_offset_ms)
                                    .is_some_and(|(actual, prior)| actual > i64::from(prior))
                        })
                    })
            }
            Self::NativeChildCompactingIsolated => {
                checkpoint.compacting == Some(false)
                    && checkpoint.sub_agents.as_ref().is_some_and(|children| {
                        children
                            .iter()
                            .any(|child| child.provider_native && child.compacting)
                    })
            }
            Self::NativeChildCompactionCount => {
                checkpoint.sub_agents.as_ref().is_some_and(|children| {
                    children.iter().any(|child| {
                        child.provider_native
                            && child.status == AgentStatus::Running
                            && child.compaction_count >= 1
                    })
                })
            }
            Self::ParentParkedRunning => {
                checkpoint.status == Some(AgentStatus::Running)
                    && checkpoint.phase == Some(TurnPhase::Parked)
            }
            Self::ParentLeftParked => {
                checkpoint
                    .phase
                    .is_some_and(|phase| phase != TurnPhase::Parked)
                    && checkpoint.parent_left_parked == Some(true)
            }
            Self::BackgroundShellListed => {
                checkpoint.background_shells.as_ref().is_some_and(|shells| {
                    shells.iter().any(|shell| {
                        shell
                            .label
                            .as_deref()
                            .is_some_and(|label| !label.trim().is_empty())
                    })
                })
            }
            Self::BackgroundShellRemoved => {
                checkpoint
                    .background_shells
                    .as_ref()
                    .is_some_and(Vec::is_empty)
                    && checkpoint.background_shell_removed_by_report == Some(true)
            }
            Self::BackgroundScriptShown => {
                checkpoint.shown_scripts.as_ref().is_some_and(|scripts| {
                    scripts.iter().any(|script| !script.label.trim().is_empty())
                })
            }
            Self::BackgroundScriptYieldsToOpenAsk => {
                checkpoint.status == Some(AgentStatus::Waiting)
                    && matches!(
                        checkpoint.open_ask,
                        Some(CheckpointOpenAsk::Present { ordinal, .. }) if ordinal >= 1
                    )
                    && checkpoint.shown_scripts.as_ref().is_some_and(Vec::is_empty)
                    && checkpoint
                        .yielding_scripts
                        .is_some_and(|yielding| yielding >= 1)
            }
            Self::ChildWaitingDelegated => {
                let Some(CheckpointDelegatedWait::Present {
                    child_id, handle, ..
                }) = checkpoint.delegated_wait.as_ref()
                else {
                    return false;
                };
                !child_id.trim().is_empty()
                    && !handle.trim().is_empty()
                    && checkpoint.sub_agents.as_ref().is_some_and(|children| {
                        children.iter().any(|child| {
                            child.provider_native
                                && child.id == *child_id
                                && child.status == AgentStatus::Waiting
                        })
                    })
                    && checkpoint.listed_asks.as_ref().is_some_and(|asks| {
                        asks.iter().any(|ask| {
                            matches!(
                                &ask.owner,
                                CheckpointAskOwner::Child { child_id: owner_id }
                                    if owner_id == child_id
                            ) && ask.ordinal >= 1
                                && ask.kind == AskKind::Permission
                        })
                    })
            }
            Self::ChildQuestionListed => checkpoint.listed_asks.as_ref().is_some_and(|asks| {
                asks.iter().any(|ask| {
                    matches!(
                        &ask.owner,
                        CheckpointAskOwner::Child { child_id } if !child_id.trim().is_empty()
                    ) && ask.ordinal >= 1
                        && ask.kind == AskKind::Question
                })
            }),
            Self::ParentWaitClearedByChild => {
                checkpoint
                    .status
                    .is_some_and(|status| status != AgentStatus::Waiting)
                    && checkpoint.open_ask == Some(CheckpointOpenAsk::Absent)
                    && checkpoint.open_ask_event
                        == Some(CheckpointOpenAskEvent::RetiredSubagentAskAnswered)
                    && checkpoint
                        .sub_agents
                        .as_ref()
                        .is_some_and(|children| children.iter().any(|child| child.provider_native))
            }
            Self::InterruptedNativeChildStopped => checkpoint
                .interrupted_native_children
                .as_ref()
                .is_some_and(|interrupted| {
                    !interrupted.is_empty()
                        && checkpoint.sub_agents.as_ref().is_some_and(|children| {
                            interrupted.iter().any(|child_id| {
                                children.iter().any(|child| {
                                    child.provider_native
                                        && child.id == *child_id
                                        && !matches!(
                                            child.status,
                                            AgentStatus::Running | AgentStatus::Waiting
                                        )
                                })
                            })
                        })
                }),
            Self::NativeChildDescription => {
                checkpoint.sub_agents.as_ref().is_some_and(|children| {
                    children.iter().any(|child| {
                        child.provider_native
                            && child
                                .description
                                .as_deref()
                                .is_some_and(|desc| !desc.trim().is_empty())
                    })
                })
            }
            Self::SubagentTurnDedup => checkpoint.subagent_turn_dedup.is_some_and(|dedup| {
                dedup.raw_child_tokens > 0
                    && dedup.raw_tokens > dedup.raw_child_tokens
                    && dedup.raw_child_usd_micros > 0
                    && dedup.raw_usd_micros > dedup.raw_child_usd_micros
                    && dedup.stats_child_tokens > 0
                    && dedup.stats_child_tokens < dedup.raw_child_tokens
                    && dedup.stats_tokens > dedup.stats_child_tokens
                    && dedup.stats_tokens < dedup.raw_tokens
                    && dedup.stats_child_usd_micros > 0
                    && dedup.stats_child_usd_micros < dedup.raw_child_usd_micros
                    && dedup.stats_usd_micros > dedup.stats_child_usd_micros
                    && dedup.stats_usd_micros < dedup.raw_usd_micros
                    && dedup.effort_tokens > dedup.raw_tokens - dedup.raw_child_tokens
                    && dedup.effort_tokens > dedup.effort_subagent_tokens
                    && dedup.effort_tokens < dedup.raw_tokens
                    && dedup.effort_usd_micros > dedup.raw_usd_micros - dedup.raw_child_usd_micros
                    && dedup.effort_usd_micros > dedup.effort_subagent_usd_micros
                    && dedup.effort_usd_micros < dedup.raw_usd_micros
                    && dedup.effort_subagent_tokens < dedup.raw_child_tokens
                    && dedup.effort_subagent_usd_micros < dedup.raw_child_usd_micros
            }),
            Self::NativeChildCost => checkpoint.sub_agents.as_ref().is_some_and(|children| {
                children.iter().any(|child| {
                    child.provider_native && child.cost_micro_usd.is_some_and(|cost| cost > 0)
                })
            }),
            Self::SubagentHeadingCountAndCost => {
                checkpoint.subagent_heading.is_some_and(|heading| {
                    heading.count >= 1 && heading.cost_micro_usd.is_some_and(|cost| cost > 0)
                })
            }
            Self::IdleAfterTurnInterrupted => {
                checkpoint.status == Some(AgentStatus::Idle)
                    && checkpoint.turn_interrupted == Some(true)
            }
            Self::CurrentTool => {
                matches!(
                    checkpoint.current_tool,
                    Some(CheckpointTool::Present { .. })
                )
            }
            Self::PermissionTool => matches!(
                checkpoint.permission_tool,
                Some(CheckpointTool::Present { .. })
            ),
            Self::PlanBody => matches!(
                checkpoint.plan_body,
                Some(CheckpointPlanBody::Present { .. })
            ),
            Self::NativeChildOutcome(outcome) => {
                checkpoint.sub_agents.as_ref().is_some_and(|children| {
                    children
                        .iter()
                        .any(|child| child.provider_native && child.outcome == Some(outcome))
                })
            }
        }
    }

    /// Whether an ordered sequence of sample `steps` witnesses this requirement.
    pub(super) fn matches_steps(self, steps: &[Step]) -> bool {
        if self == Self::WaitingAskCleared {
            let mut waited_ordinals = std::collections::BTreeSet::new();
            for step in steps {
                let Step::Checkpoint(checkpoint) = step else {
                    continue;
                };
                if checkpoint.status == Some(AgentStatus::Waiting)
                    && let Some(CheckpointOpenAsk::Present { ordinal, .. }) = checkpoint.open_ask
                    && ordinal >= 1
                {
                    waited_ordinals.insert(ordinal);
                } else if checkpoint
                    .status
                    .is_some_and(|status| status != AgentStatus::Waiting)
                    && matches!(checkpoint.open_ask, Some(CheckpointOpenAsk::Absent))
                    && checkpoint
                        .open_ask_event
                        .is_some_and(CheckpointOpenAskEvent::is_retired)
                    && let Some(ordinal) = checkpoint.retired_ask_ordinal
                    && waited_ordinals.contains(&ordinal)
                {
                    return true;
                }
            }
            return false;
        }
        if self == Self::AccountSignedOut {
            let mut saw_logged_in = false;
            for step in steps {
                let Step::Checkpoint(checkpoint) = step else {
                    continue;
                };
                let Some(login) = checkpoint.account_login else {
                    continue;
                };
                if login.status == CheckpointAccountStatus::LoggedIn
                    && login.panel_present
                    && login.panel_logged_in
                {
                    saw_logged_in = true;
                } else if saw_logged_in
                    && login.status == CheckpointAccountStatus::LoggedOut
                    && login.panel_present
                    && !login.panel_logged_in
                {
                    return true;
                }
            }
            return false;
        }
        if self == Self::AccountCredentialSwitch {
            let mut last_offset_ms: Option<u32> = None;
            let mut checkpoints: Vec<(i64, &Checkpoint)> = Vec::new();
            for step in steps {
                match step {
                    Step::Input(input) => {
                        last_offset_ms = Some(input.offset_ms);
                    }
                    Step::Checkpoint(checkpoint) => {
                        let offset_ms = checkpoint
                            .offset_ms
                            .unwrap_or_else(|| last_offset_ms.unwrap_or(0));
                        last_offset_ms = Some(offset_ms);
                        checkpoints.push((i64::from(offset_ms), checkpoint));
                    }
                }
            }
            let mut saw_excluded_slot = false;
            for (earlier_idx, &(_, earlier)) in checkpoints.iter().enumerate() {
                let Some(earlier_key) = earlier.account_key_ordinal.filter(|&key| key > 0) else {
                    continue;
                };
                let Some(earlier_windows) = earlier.account_windows.as_deref() else {
                    continue;
                };
                for &(later_offset_ms, later) in &checkpoints[earlier_idx + 1..] {
                    let Some(later_key) = later.account_key_ordinal.filter(|&key| key > 0) else {
                        continue;
                    };
                    if later_key == earlier_key {
                        continue;
                    }
                    let Some(later_windows) = later.account_windows.as_deref() else {
                        continue;
                    };
                    for window in earlier_windows {
                        let carryable = window.used_percentage.is_some_and(|pct| pct <= 100)
                            && window
                                .resets_at_offset_ms
                                .is_some_and(|reset| reset > later_offset_ms);
                        if !carryable {
                            continue;
                        }
                        if later_windows.contains(window) {
                            return false;
                        }
                        let slot_filled = later_windows.iter().any(|later_window| {
                            later_window.duration_mins == window.duration_mins
                                && later_window.scope == window.scope
                        });
                        if !slot_filled {
                            saw_excluded_slot = true;
                        }
                    }
                }
            }
            return saw_excluded_slot;
        }
        let mut prior_input_offset_ms = None;
        let mut latest_input_offset_ms = None;
        for step in steps {
            match step {
                Step::Input(input) => {
                    prior_input_offset_ms = latest_input_offset_ms;
                    latest_input_offset_ms = Some(input.offset_ms);
                }
                Step::Checkpoint(checkpoint) => {
                    if self.matches(checkpoint, prior_input_offset_ms) {
                        return true;
                    }
                }
            }
        }
        false
    }
}

fn has_valid_tool_counts(tool_calls: u64, tools: &std::collections::BTreeMap<String, u64>) -> bool {
    tool_calls > 0
        && !tools.is_empty()
        && tools
            .iter()
            .all(|(name, &count)| !name.trim().is_empty() && count > 0)
        && tools.values().copied().sum::<u64>() == tool_calls
}

impl Serialize for CheckWitness {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::Status(status) => map.serialize_entry("status", status)?,
            Self::StatusIn(statuses) => map.serialize_entry("status_in", statuses)?,
            Self::ContextFillPct => map.serialize_entry("context_fill_pct", &true)?,
            Self::CardPresent(present) => map.serialize_entry("card_present", present)?,
            Self::AgentRowCount(count) => map.serialize_entry("agent_row_count", count)?,
            Self::RowId => map.serialize_entry("row_id", &true)?,
            Self::PaneId => map.serialize_entry("pane_id", &true)?,
            Self::FirstPrompt => map.serialize_entry("first_prompt", &true)?,
            Self::Prompt => map.serialize_entry("prompt", &true)?,
            Self::ActivityDescription => map.serialize_entry("activity_description", &true)?,
            Self::TurnErrorLabel => map.serialize_entry("turn_error_label", &true)?,
            Self::Phase(phase) => map.serialize_entry("phase", phase)?,
            Self::ToolCalls => map.serialize_entry("tool_calls", &true)?,
            Self::ToolRepeat => map.serialize_entry("tool_repeat", &true)?,
            Self::CurrentTool => map.serialize_entry("current_tool", &true)?,
            Self::PermissionTool => map.serialize_entry("permission_tool", &true)?,
            Self::PlanBody => map.serialize_entry("plan_body", &true)?,
            Self::Compacting(compacting) => map.serialize_entry("compacting", compacting)?,
            Self::CompactionCount => map.serialize_entry("compaction_count", &true)?,
            Self::Model => map.serialize_entry("model", &true)?,
            Self::Effort => map.serialize_entry("effort", &true)?,
            Self::ThinkingEnabled(enabled) => map.serialize_entry("thinking_enabled", enabled)?,
            Self::Fast(fast) => map.serialize_entry("fast", fast)?,
            Self::PermissionMode => map.serialize_entry("permission_mode", &true)?,
            Self::SessionEndReason => map.serialize_entry("session_end_reason", &true)?,
            Self::RequestRetry => map.serialize_entry("request_retry", &true)?,
            Self::LastActivityOffsetMs => map.serialize_entry("last_activity_offset_ms", &true)?,
            Self::RegisteredAtOffsetMs => map.serialize_entry("registered_at_offset_ms", &true)?,
            Self::ReportedContextWindow => map.serialize_entry("reported_context_window", &true)?,
            Self::CompactionScale => map.serialize_entry("compaction_scale", &true)?,
            Self::PostCompactionEstimate => {
                map.serialize_entry("post_compaction_estimate", &true)?
            }
            Self::LatestFreshInputTokens => {
                map.serialize_entry("latest_fresh_input_tokens", &true)?
            }
            Self::LatestOutputTokens => map.serialize_entry("latest_output_tokens", &true)?,
            Self::LatestCacheReadTokens => {
                map.serialize_entry("latest_cache_read_tokens", &true)?
            }
            Self::LatestCacheWriteTokens => {
                map.serialize_entry("latest_cache_write_tokens", &true)?
            }
            Self::SessionUsage => map.serialize_entry("session_usage", &true)?,
            Self::SessionCacheHitPct => map.serialize_entry("session_cache_hit_pct", &true)?,
            Self::SessionElapsed => map.serialize_entry("session_elapsed", &true)?,
            Self::SessionLinesChanged => map.serialize_entry("session_lines_changed", &true)?,
            Self::RunningSessionCost => map.serialize_entry("running_session_cost", &true)?,
            Self::DefaultWindowFill => map.serialize_entry("default_window_fill", &true)?,
            Self::PromptCacheClock => map.serialize_entry("prompt_cache_clock", &true)?,
            Self::AccountId => map.serialize_entry("account_id", &true)?,
            Self::AccountPlan => map.serialize_entry("account_plan", &true)?,
            Self::AccountMetered(metered) => map.serialize_entry("account_metered", metered)?,
            Self::AccountSignedOut => map.serialize_entry("account_signed_out", &true)?,
            Self::AccountFiveHourWindow => {
                map.serialize_entry("account_five_hour_window", &true)?
            }
            Self::AccountWeeklyWindow => map.serialize_entry("account_weekly_window", &true)?,
            Self::AccountOtherDurationWindow => {
                map.serialize_entry("account_other_duration_window", &true)?
            }
            Self::AccountModelSubLimit => map.serialize_entry("account_model_sub_limit", &true)?,
            Self::AccountExtraCredits => map.serialize_entry("account_extra_credits", &true)?,
            Self::AccountGatewaySpendLimit => {
                map.serialize_entry("account_gateway_spend_limit", &true)?
            }
            Self::AccountCapacity => map.serialize_entry("account_capacity", &true)?,
            Self::AccountLapsedSubscription => {
                map.serialize_entry("account_lapsed_subscription", &true)?
            }
            Self::AccountCredentialSwitch => {
                map.serialize_entry("account_credential_switch", &true)?
            }
            Self::HistoryEffortTokens => map.serialize_entry("history_effort_tokens", &true)?,
            Self::HistoryTranscriptPath => map.serialize_entry("history_transcript_path", &true)?,
            Self::HistoryReadableMessages => {
                map.serialize_entry("history_readable_messages", &true)?
            }
            Self::HistoryOutsideRimzSpend => {
                map.serialize_entry("history_outside_rimz_spend", &true)?
            }
            Self::HistoryWorkspaceSpend => map.serialize_entry("history_workspace_spend", &true)?,
            Self::HistoryInputOutput => map.serialize_entry("history_input_output", &true)?,
            Self::HistoryCacheReads => map.serialize_entry("history_cache_reads", &true)?,
            Self::HistoryCacheWrites => map.serialize_entry("history_cache_writes", &true)?,
            Self::HistoryModelSpendDollars => {
                map.serialize_entry("history_model_spend_dollars", &true)?
            }
            Self::HistoryFastModePricing => {
                map.serialize_entry("history_fast_mode_pricing", &true)?
            }
            Self::HistorySpendDedup => map.serialize_entry("history_spend_dedup", &true)?,
            Self::HistorySubagentSpend => map.serialize_entry("history_subagent_spend", &true)?,
            Self::HistoryStatsToolCounts => {
                map.serialize_entry("history_stats_tool_counts", &true)?
            }
            Self::HistoryModelTokensPerSec => {
                map.serialize_entry("history_model_tokens_per_sec", &true)?;
            }
            Self::WaitingAskCleared => map.serialize_entry("waiting_ask_cleared", &true)?,
            Self::WaitingWithListedBlockingAsk(kind) => {
                map.serialize_entry("waiting_with_listed_blocking_ask", kind)?;
            }
            Self::QuestionExtraCount => map.serialize_entry("question_extra_count", &true)?,
            Self::RunningWithQueuedAsks => {
                map.serialize_entry("running_with_queued_asks", &true)?
            }
            Self::SuccessWithoutOpenAsk => {
                map.serialize_entry("success_without_open_ask", &true)?
            }
            Self::WaitingAskKeptAfterUnrelatedTool => {
                map.serialize_entry("waiting_ask_kept_after_unrelated_tool", &true)?;
            }
            Self::AskRetiredByErrorWithStatusIn(statuses) => {
                map.serialize_entry("ask_retired_by_error_with_status_in", statuses)?;
            }
            Self::AskRetiredByResume => {
                map.serialize_entry("ask_retired_by_resume", &true)?;
            }
            Self::WaitingAskKeptAfterParkedTurnEnd => {
                map.serialize_entry("waiting_ask_kept_after_parked_turn_end", &true)?;
            }
            Self::WaitingDetailFreeQuestion => {
                map.serialize_entry("waiting_detail_free_question", &true)?;
            }
            Self::ListedQuestionWithContext => {
                map.serialize_entry("listed_question_with_context", &true)?;
            }
            Self::ListedQuestionWithDescribedOption => {
                map.serialize_entry("listed_question_with_described_option", &true)?;
            }
            Self::ListedQuestionMultiSelect => {
                map.serialize_entry("listed_question_multi_select", &true)?;
            }
            Self::RecordedAskAnswer => {
                map.serialize_entry("recorded_ask_answer", &true)?;
            }
            Self::AutoReviewPermissionSettled => {
                map.serialize_entry("auto_review_permission_settled", &true)?;
            }
            Self::UntrustedFolderGuidance => {
                map.serialize_entry("untrusted_folder_guidance", &true)?;
            }
            Self::HooksUntrustedWithRemedy => {
                map.serialize_entry("hooks_untrusted_with_remedy", &true)?;
            }
            Self::NativeChildSettled => map.serialize_entry("native_child_settled", &true)?,
            Self::NativeChildNamed => map.serialize_entry("native_child_named", &true)?,
            Self::NativeChildModel => map.serialize_entry("native_child_model", &true)?,
            Self::NativeChildEffort => map.serialize_entry("native_child_effort", &true)?,
            Self::NativeChildTokens => map.serialize_entry("native_child_tokens", &true)?,
            Self::NativeChildWorking => map.serialize_entry("native_child_working", &true)?,
            Self::NativeChildCompacting => map.serialize_entry("native_child_compacting", &true)?,
            Self::NativeChildParked => map.serialize_entry("native_child_parked", &true)?,
            Self::NativeChildStatus(status) => {
                map.serialize_entry("native_child_status", status)?
            }
            Self::NativeChildOutcome(outcome) => {
                map.serialize_entry("native_child_outcome", outcome)?
            }
            Self::NativeChildToolActivity => {
                map.serialize_entry("native_child_tool_activity", &true)?;
            }
            Self::NativeChildCompactingIsolated => {
                map.serialize_entry("native_child_compacting_isolated", &true)?;
            }
            Self::NativeChildCompactionCount => {
                map.serialize_entry("native_child_compaction_count", &true)?;
            }
            Self::ParentParkedRunning => map.serialize_entry("parent_parked_running", &true)?,
            Self::ParentLeftParked => map.serialize_entry("parent_left_parked", &true)?,
            Self::BackgroundShellListed => map.serialize_entry("background_shell_listed", &true)?,
            Self::BackgroundShellRemoved => {
                map.serialize_entry("background_shell_removed", &true)?;
            }
            Self::BackgroundScriptShown => map.serialize_entry("background_script_shown", &true)?,
            Self::BackgroundScriptYieldsToOpenAsk => {
                map.serialize_entry("background_script_yields_to_open_ask", &true)?;
            }
            Self::ChildWaitingDelegated => map.serialize_entry("child_waiting_delegated", &true)?,
            Self::ChildQuestionListed => map.serialize_entry("child_question_listed", &true)?,
            Self::ParentWaitClearedByChild => {
                map.serialize_entry("parent_wait_cleared_by_child", &true)?;
            }
            Self::InterruptedNativeChildStopped => {
                map.serialize_entry("interrupted_native_child_stopped", &true)?;
            }
            Self::NativeChildDescription => {
                map.serialize_entry("native_child_description", &true)?;
            }
            Self::SubagentTurnDedup => {
                map.serialize_entry("subagent_turn_dedup", &true)?;
            }
            Self::NativeChildCost => {
                map.serialize_entry("native_child_cost", &true)?;
            }
            Self::SubagentHeadingCountAndCost => {
                map.serialize_entry("subagent_heading_count_and_cost", &true)?;
            }
            Self::IdleAfterTurnInterrupted => {
                map.serialize_entry("idle_after_turn_interrupted", &true)?;
            }
        }
        map.end()
    }
}

/// Replay check binding an observation element to one scenario and its checkpoint witnesses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct ElementCheck {
    pub(super) scenario: &'static str,
    pub(super) witnesses: &'static [CheckWitness],
}

/// Structural reason an observation element cannot be proven by sample replay channels alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum NotReplayProvableReason {
    /// Predicate depends on live launch or pane process recognition that synthetic replay panes
    /// bypass.
    NeedsLiveLaunch,
    /// Predicate depends on a live provider background server (daemon owner or loaded-session
    /// evidence) outside the local replay channels.
    NeedsProviderServer,
}

impl NotReplayProvableReason {
    /// Every defined not-replay-provable reason in canonical order.
    #[cfg(test)]
    pub(super) const ALL: [Self; 2] = [Self::NeedsLiveLaunch, Self::NeedsProviderServer];

    /// Stable snake_case identifier serialized into `elements[].not_replay_provable`.
    pub(super) const fn id(self) -> &'static str {
        match self {
            Self::NeedsLiveLaunch => "needs_live_launch",
            Self::NeedsProviderServer => "needs_provider_server",
        }
    }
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
    NoPreToolActivity,
    NoCurrentTool,
    NoPermissionTool,
    NoPlanBody,
    NoPlanApprovalAsk,
    NoQuestionAsk,
    NoQueuedQuestions,
    NoLivePermissionMode,
    NoSessionEndReason,
    NoRequestRetry,
    NoNativeChildLifecycle,
    NoNativeChildOutcome,
    NoNativeChildCost,
    NoBackgroundShells,
    NoBackgroundScripts,
    NoLiveContext,
    NoAccountLoginSurface,
}

impl ObservationUnsupportedReason {
    /// Every defined observation unsupported reason in canonical order.
    #[cfg(test)]
    pub(super) const ALL: [Self; 23] = [
        Self::RequestStartsUnrecorded,
        Self::NoToolInputKey,
        Self::NoDaemonHookedSessions,
        Self::NoDefaultContextWindow,
        Self::NoPlanCapacities,
        Self::NoAutoReviewPermission,
        Self::NoPreToolActivity,
        Self::NoCurrentTool,
        Self::NoPermissionTool,
        Self::NoPlanBody,
        Self::NoPlanApprovalAsk,
        Self::NoQuestionAsk,
        Self::NoQueuedQuestions,
        Self::NoLivePermissionMode,
        Self::NoSessionEndReason,
        Self::NoRequestRetry,
        Self::NoNativeChildLifecycle,
        Self::NoNativeChildOutcome,
        Self::NoNativeChildCost,
        Self::NoBackgroundShells,
        Self::NoBackgroundScripts,
        Self::NoLiveContext,
        Self::NoAccountLoginSurface,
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
            Self::NoPreToolActivity => "no_pre_tool_activity",
            Self::NoCurrentTool => "no_current_tool",
            Self::NoPermissionTool => "no_permission_tool",
            Self::NoPlanBody => "no_plan_body",
            Self::NoPlanApprovalAsk => "no_plan_approval_ask",
            Self::NoQuestionAsk => "no_question_ask",
            Self::NoQueuedQuestions => "no_queued_questions",
            Self::NoLivePermissionMode => "no_live_permission_mode",
            Self::NoSessionEndReason => "no_session_end_reason",
            Self::NoRequestRetry => "no_request_retry",
            Self::NoNativeChildLifecycle => "no_native_child_lifecycle",
            Self::NoNativeChildOutcome => "no_native_child_outcome",
            Self::NoNativeChildCost => "no_native_child_cost",
            Self::NoBackgroundShells => "no_background_shells",
            Self::NoBackgroundScripts => "no_background_scripts",
            Self::NoLiveContext => "no_live_context",
            Self::NoAccountLoginSurface => "no_account_login_surface",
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
            Self::NoPreToolActivity => !spec.capabilities.observations.pre_tool_activity,
            Self::NoCurrentTool => !spec.may_supply(ValueClass::Card(CardValue::CurrentTool)),
            Self::NoPermissionTool => !spec.may_supply(ValueClass::Card(CardValue::PermissionTool)),
            Self::NoPlanBody => !spec.may_supply(ValueClass::Card(CardValue::PlanBody)),
            Self::NoPlanApprovalAsk => !spec.capabilities.observations.plan_approval_ask,
            Self::NoQuestionAsk => !spec.capabilities.observations.question_ask,
            Self::NoQueuedQuestions => {
                !spec.may_supply(ValueClass::Card(CardValue::QueuedQuestion))
            }
            Self::NoLivePermissionMode => {
                !spec.may_supply(ValueClass::Card(CardValue::LivePermissionMode))
            }
            Self::NoSessionEndReason => {
                !spec.may_supply(ValueClass::Card(CardValue::SessionEndReason))
            }
            Self::NoRequestRetry => !spec.may_supply(ValueClass::Card(CardValue::RequestRetry)),
            Self::NoNativeChildLifecycle => !spec.capabilities.observations.native_child_lifecycle,
            Self::NoNativeChildOutcome => {
                !spec.may_supply(ValueClass::SubAgent(SubAgentValue::Outcome))
            }
            Self::NoNativeChildCost => !spec.capabilities.observations.native_child_cost,
            Self::NoBackgroundShells => !spec.capabilities.observations.background_shells,
            Self::NoBackgroundScripts => !spec.capabilities.observations.background_scripts,
            Self::NoLiveContext => !spec.may_supply(ValueClass::Card(CardValue::ContextGauge)),
            Self::NoAccountLoginSurface => {
                !spec.may_supply(ValueClass::Panel(ProviderPanelValue::Plan))
            }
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
    pub(super) not_replay_provable: Option<NotReplayProvableReason>,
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
            not_replay_provable: None,
            unsupported_if: None,
        }
    }

    /// Restrict applicability to built-in adapters outside `kinds` (documented n/a cells only).
    pub(super) const fn except(mut self, kinds: &'static [&'static str]) -> Self {
        self.applicability = Applicability::Except(kinds);
        self
    }

    /// Bind this element to a replay scenario and required checkpoint witnesses.
    pub(super) const fn with_check(
        mut self,
        scenario: &'static str,
        witnesses: &'static [CheckWitness],
    ) -> Self {
        self.check = Some(ElementCheck {
            scenario,
            witnesses,
        });
        self
    }

    /// Mark this element as structurally unprovable by sample replay channels alone.
    pub(super) const fn not_replay_provable(mut self, reason: NotReplayProvableReason) -> Self {
        self.not_replay_provable = Some(reason);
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
    not_replay_provable: Option<&'static str>,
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
                not_replay_provable: element.not_replay_provable.map(NotReplayProvableReason::id),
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
    // State (42)
    ObservationElement::new(
        "state.card_before_first_prompt",
        "S1",
        Area::State,
        "A projected card (SidebarRow with AgentCard::status idle and non-provisional SidebarRow::id) appears before the first prompt.",
    )
    .with_check(
        "session_startup",
        &[CheckWitness::Status(AgentStatus::Idle), CheckWitness::RowId],
    ),
    ObservationElement::new(
        "state.hand_started_session",
        "S3",
        Area::State,
        "Projected card (SidebarRow::id and SidebarRow::pane) binds a hand-started room-pane session to its provider session id.",
    )
    .not_replay_provable(NotReplayProvableReason::NeedsLiveLaunch),
    ObservationElement::new(
        "state.resumed_session_attaches",
        "S4",
        Area::State,
        "Projected card (SidebarRow::id and SidebarRow::pane) attaches to the resumed provider session before a new prompt.",
    )
    .with_check(
        "resume_session",
        &[
            CheckWitness::Status(AgentStatus::Idle),
            CheckWitness::RowId,
            CheckWitness::PaneId,
        ],
    ),
    ObservationElement::new(
        "state.daemon_session_tracked",
        "S5",
        Area::State,
        "A session owned by a provider background server projects a live AgentCard in the snapshot without a local pane process.",
    )
    .not_replay_provable(NotReplayProvableReason::NeedsProviderServer),
    ObservationElement::new(
        "state.turn_starts",
        "S7",
        Area::State,
        "Projected card status (AgentCard::status) becomes running when a prompt starts a turn.",
    )
    .with_check("turn_starts", &[CheckWitness::Status(AgentStatus::Running)]),
    ObservationElement::new(
        "state.prompt_shown",
        "S8",
        Area::State,
        "Projected card prompt and activity text (AgentCard::first_prompt, AgentCard::prompt, and AgentCard::activity_description) reflect what the user typed.",
    )
    .with_check(
        "turn_starts",
        &[
            CheckWitness::FirstPrompt,
            CheckWitness::Prompt,
            CheckWitness::ActivityDescription,
        ],
    ),
    ObservationElement::new(
        "state.mid_turn_description_updates",
        "S9",
        Area::State,
        "Projected card latest prompt (AgentCard::prompt, and AgentCard::activity_description when no earlier label pins it) updates when a message is taken in mid-turn.",
    )
    .with_check(
        "mid_turn_steer",
        &[
            CheckWitness::Status(AgentStatus::Running),
            CheckWitness::Prompt,
            CheckWitness::ActivityDescription,
        ],
    ),
    ObservationElement::new(
        "state.turn_ends",
        "S10",
        Area::State,
        "Projected card status (AgentCard::status) becomes success when a normal reply ends the turn.",
    )
    .with_check("turn_ends", &[CheckWitness::Status(AgentStatus::Success)]),
    ObservationElement::new(
        "state.turn_error_label",
        "S11",
        Area::State,
        "Projected card status (AgentCard::status) leaves running and AgentCard::turn_error_label carries the provider error text.",
    )
    .with_check(
        "turn_error",
        &[
            CheckWitness::StatusIn(&[AgentStatus::Failed, AgentStatus::Paused]),
            CheckWitness::TurnErrorLabel,
        ],
    ),
    ObservationElement::new(
        "state.turn_limit_outcome",
        "S12",
        Area::State,
        "Projected card status (AgentCard::status) becomes failed or paused rather than success when a turn hits a turn or token limit.",
    )
    .with_check(
        "turn_limit",
        &[CheckWitness::StatusIn(&[
            AgentStatus::Failed,
            AgentStatus::Paused,
        ])],
    ),
    ObservationElement::new(
        "state.denial_vs_interrupt",
        "S13",
        Area::State,
        "Projected card status (AgentCard::status) settles to idle on Escape interruption and to failed with AgentCard::turn_error_label on a provider denial or refusal.",
    )
    .with_check(
        "denial_vs_interrupt",
        &[
            CheckWitness::Status(AgentStatus::Idle),
            CheckWitness::Status(AgentStatus::Failed),
            CheckWitness::TurnErrorLabel,
        ],
    ),
    ObservationElement::new(
        "state.pre_tool_activity",
        "S17",
        Area::State,
        "Projected row activity (SidebarRow::last_activity) and running state update from a pre-tool signal before the tool completes.",
    )
    .with_check(
        "pre_tool_progress",
        &[
            CheckWitness::Status(AgentStatus::Running),
            CheckWitness::LastActivityOffsetMs,
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::NoPreToolActivity),
    ObservationElement::new(
        "state.current_tool",
        "S71",
        Area::State,
        "Projected running card current tool (AgentCard::current_tool()) surfaces the active tool name (and optional target) from a pre-tool hook while the tool runs.",
    )
    .with_check(
        "pre_tool_progress",
        &[
            CheckWitness::Status(AgentStatus::Running),
            CheckWitness::CurrentTool,
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::NoCurrentTool),
    ObservationElement::new(
        "state.tool_call_counted",
        "S18",
        Area::State,
        "Projected card tool tally (AgentCard::tool_calls) increments the completed tool's count under its reported name.",
    )
    .with_check("tool_progress", &[CheckWitness::ToolCalls]),
    ObservationElement::new(
        "state.tool_loop_warning",
        "S19",
        Area::State,
        "Projected card repeat tracker (AgentCard::tool_repeat) records consecutive identical tool calls for the loop warning.",
    )
    .with_check("tool_loop", &[CheckWitness::ToolRepeat])
    .unsupported_if(ObservationUnsupportedReason::NoToolInputKey),
    ObservationElement::new(
        "state.tool_effect_phase",
        "S20",
        Area::State,
        "Projected card phase (AgentCard::phase) becomes acting on a file-editing tool and stays reasoning on non-editing tool progress.",
    )
    .with_check(
        "tool_progress",
        &[
            CheckWitness::Phase(TurnPhase::Reasoning),
            CheckWitness::Phase(TurnPhase::Acting),
        ],
    ),
    ObservationElement::new(
        "state.manual_compact_starts",
        "S25",
        Area::State,
        "Projected card compaction flag (AgentCard::compacting) becomes true when manual compaction starts.",
    )
    .with_check("manual_compact", &[CheckWitness::Compacting(true)]),
    ObservationElement::new(
        "state.compaction_finishes",
        "S26",
        Area::State,
        "Projected card compaction flag (AgentCard::compacting) clears and AgentCard::compaction_count increments when compaction finishes.",
    )
    .with_check(
        "manual_compact",
        &[CheckWitness::Compacting(false), CheckWitness::CompactionCount],
    ),
    ObservationElement::new(
        "state.clean_session_exit",
        "S29",
        Area::State,
        "Clean session exit removes the session's AgentCard from the projected live SidebarSnapshot rows.",
    )
    .with_check(
        "clean_exit",
        &[
            CheckWitness::CardPresent(true),
            CheckWitness::CardPresent(false),
        ],
    ),
    ObservationElement::new(
        "state.closed_daemon_reaped",
        "S32",
        Area::State,
        "A server-backed session absent from DaemonSessionEvidence::loaded_session_ids is reaped so its AgentCard leaves the projected snapshot.",
    )
    .not_replay_provable(NotReplayProvableReason::NeedsProviderServer)
    .unsupported_if(ObservationUnsupportedReason::NoDaemonHookedSessions),
    ObservationElement::new(
        "state.hookless_turn_error",
        "S33",
        Area::State,
        "Projected card status (AgentCard::status) becomes failed or paused with AgentCard::turn_error_label from context turn_error when no Stop hook arrived.",
    )
    .with_check(
        "hookless_turn_error",
        &[
            CheckWitness::StatusIn(&[AgentStatus::Failed, AgentStatus::Paused]),
            CheckWitness::TurnErrorLabel,
        ],
    ),
    ObservationElement::new(
        "state.no_request_alert",
        "S35",
        Area::State,
        "Projected card status (AgentCard::status) becomes waiting with a no-request AgentCard::turn_error_label when no recorded_request_at arrives after turn start.",
    )
    .with_check(
        "no_request_alert",
        &[
            CheckWitness::Status(AgentStatus::Waiting),
            CheckWitness::TurnErrorLabel,
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::RequestStartsUnrecorded),
    ObservationElement::new(
        "state.follows_fresh_clear",
        "S36",
        Area::State,
        "The pane's projected card (SidebarRow::id) switches to the new SessionOrigin::Fresh session after /clear without duplicating the card.",
    )
    .with_check(
        "fresh_clear",
        &[CheckWitness::RowId, CheckWitness::AgentRowCount(1)],
    ),
    ObservationElement::new(
        "state.follows_same_pane_fork",
        "S37",
        Area::State,
        "The pane's projected card (SidebarRow::id) switches to the SessionOrigin::Forked session in the same pane.",
    )
    .with_check("same_pane_fork", &[CheckWitness::RowId]),
    ObservationElement::new(
        "state.follows_compact_rotation",
        "S39",
        Area::State,
        "The pane's projected card (SidebarRow::id) follows the compacted_from successor session while preserving card continuity (AgentCard::registered_at).",
    )
    .except(&["antigravity"])
    .with_check(
        "compact_rotation",
        &[CheckWitness::RowId, CheckWitness::RegisteredAtOffsetMs],
    ),
    ObservationElement::new(
        "state.rewind_updates_card",
        "S40",
        Area::State,
        "Rewinding a conversation updates the existing AgentCard for the same SidebarRow::id without creating a second card.",
    )
    .with_check(
        "conversation_rewind",
        &[
            CheckWitness::RowId,
            CheckWitness::AgentRowCount(1),
            CheckWitness::Prompt,
        ],
    ),
    ObservationElement::new(
        "state.model_live_switches",
        "S41",
        Area::State,
        "Projected card model (AgentCard::context.model_id and AgentCard::model) reflects the active model and updates on live model switches.",
    )
    .with_check("model_switch", &[CheckWitness::Model]),
    ObservationElement::new(
        "state.reasoning_effort",
        "S42",
        Area::State,
        "Projected card effort (AgentCard::context.effort and AgentCard::effort) reports the session's active reasoning effort.",
    )
    .with_check("turn_ends", &[CheckWitness::Effort]),
    ObservationElement::new(
        "state.thinking_label",
        "S43",
        Area::State,
        "Projected card context (AgentCard::context.thinking_enabled) reports true when thinking is enabled without a named effort level.",
    )
    .with_check("thinking_mode", &[CheckWitness::ThinkingEnabled(true)]),
    ObservationElement::new(
        "state.fast_mode_live",
        "S44",
        Area::State,
        "Projected card fast-mode flag (AgentCard::fast) follows live fast-mode toggles reported in AgentContext::fast.",
    )
    .with_check(
        "fast_mode_toggle",
        &[CheckWitness::Fast(true), CheckWitness::Fast(false)],
    ),
    ObservationElement::new(
        "state.session_title_description",
        "S47",
        Area::State,
        "Projected card activity text (AgentCard::activity_description) uses AgentContext::session_name when the session has a title.",
    )
    .with_check("session_title", &[CheckWitness::ActivityDescription]),
    ObservationElement::new(
        "state.usage_limit_pauses",
        "S50",
        Area::State,
        "Projected card status (AgentCard::status) becomes paused with AgentCard::turn_error_label rather than failed on a usage-limit error.",
    )
    .with_check(
        "usage_limit_pause",
        &[
            CheckWitness::Status(AgentStatus::Paused),
            CheckWitness::TurnErrorLabel,
        ],
    ),
    ObservationElement::new(
        "state.overload_pauses",
        "S53",
        Area::State,
        "Projected card status (AgentCard::status) becomes paused with AgentCard::turn_error_label when the provider reports overload.",
    )
    .with_check(
        "overload_pause",
        &[
            CheckWitness::Status(AgentStatus::Paused),
            CheckWitness::TurnErrorLabel,
        ],
    ),
    ObservationElement::new(
        "state.late_tool_ignored",
        "S56",
        Area::State,
        "Projected card status (AgentCard::status) remains settled when a late ToolUsed arrives carrying the ended turn's turn_id.",
    )
    .with_check(
        "late_tool_after_stop",
        &[CheckWitness::Status(AgentStatus::Success)],
    ),
    ObservationElement::new(
        "state.editing_phase",
        "S62",
        Area::State,
        "Projected card phase (AgentCard::phase) advances to acting once the turn observes its first ToolEffect::Editing call.",
    )
    .with_check("tool_progress", &[CheckWitness::Phase(TurnPhase::Acting)]),
    ObservationElement::new(
        "state.non_edit_progress",
        "S63",
        Area::State,
        "Non-editing tool progress advances SidebarRow::last_activity while leaving AgentCard::phase at reasoning rather than acting.",
    )
    .with_check(
        "tool_progress",
        &[
            CheckWitness::LastActivityOffsetMs,
            CheckWitness::Phase(TurnPhase::Reasoning),
        ],
    ),
    ObservationElement::new(
        "state.hookless_review_settles",
        "S65",
        Area::State,
        "Projected card status (AgentCard::status) settles to success from TurnSettleOutcome::Complete when a review finishes without a Stop hook.",
    )
    .with_check(
        "hookless_review",
        &[CheckWitness::Status(AgentStatus::Success)],
    ),
    ObservationElement::new(
        "state.manual_compact_releases",
        "S66",
        Area::State,
        "Projected card status (AgentCard::status) settles to idle when a manual CompactionEnded (auto: Some(false)) finishes over a stale running or waiting state.",
    )
    .with_check(
        "manual_compact",
        &[
            CheckWitness::Compacting(false),
            CheckWitness::Status(AgentStatus::Idle),
        ],
    ),
    ObservationElement::new(
        "state.safety_outage_pauses",
        "S67",
        Area::State,
        "Projected card status (AgentCard::status) becomes paused with an outage AgentCard::turn_error_label rather than failed on a safety-check outage.",
    )
    .with_check(
        "safety_outage_pause",
        &[
            CheckWitness::Status(AgentStatus::Paused),
            CheckWitness::TurnErrorLabel,
        ],
    ),
    ObservationElement::new(
        "state.side_question_isolated",
        "S70",
        Area::State,
        "A SessionOrigin::SideConversation creates no SidebarRow and leaves the main pane's AgentCard status, id, and prompt unchanged.",
    )
    .with_check(
        "side_question",
        &[
            CheckWitness::StatusIn(&[
                AgentStatus::Idle,
                AgentStatus::Success,
                AgentStatus::Running,
            ]),
            CheckWitness::RowId,
            CheckWitness::Prompt,
            CheckWitness::AgentRowCount(1),
        ],
    ),
    ObservationElement::new(
        "state.live_permission_mode",
        "S71",
        Area::State,
        "Projected card live permission mode (AgentCard::live_permission_mode) reports the active mode reported in AgentContext::permission_mode.",
    )
    .with_check("turn_ends", &[CheckWitness::PermissionMode])
    .unsupported_if(ObservationUnsupportedReason::NoLivePermissionMode),
    ObservationElement::new(
        "state.session_end_reason",
        "S72",
        Area::State,
        "Ended root session state (AgentState::end_reason) records the structured session end reason reported on SessionEnd / session_shutdown / session_ended.",
    )
    .with_check("clean_exit", &[CheckWitness::SessionEndReason])
    .unsupported_if(ObservationUnsupportedReason::NoSessionEndReason),
    ObservationElement::new(
        "state.request_retry",
        "S73",
        Area::State,
        "Projected card request retry (AgentCard::request_retry and CardDescription::Retrying) surfaces transient provider retry state while running without a turn error and clears when the request proceeds or the turn settles.",
    )
    .with_check(
        "request_retry",
        &[
            CheckWitness::RequestRetry,
            CheckWitness::Status(AgentStatus::Success),
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::NoRequestRetry),
    // LiveFigures (15)
    ObservationElement::new(
        "live_figures.context_fill",
        "F1",
        Area::LiveFigures,
        "Projected card context fill (AgentCard::context_fill().display_percent()) reports the context window percentage.",
    )
    .with_check("context_fill", &[CheckWitness::ContextFillPct])
    .unsupported_if(ObservationUnsupportedReason::NoLiveContext),
    ObservationElement::new(
        "live_figures.context_window_size",
        "F2",
        Area::LiveFigures,
        "Projected card context meter (AgentCard::context.tokens.context_window_size and SidebarRow::context_meter capacity) reports the model's window size.",
    )
    .with_check("context_fill", &[CheckWitness::ReportedContextWindow]),
    ObservationElement::new(
        "live_figures.compaction_point_scale",
        "F3",
        Area::LiveFigures,
        "Projected card context meter (SidebarRow::context_meter under compaction scale) sets compact_at and scales percent to NativeCompaction::point.",
    )
    .with_check("context_fill", &[CheckWitness::CompactionScale]),
    ObservationElement::new(
        "live_figures.post_compaction_estimate",
        "F4",
        Area::LiveFigures,
        "Projected card context fill and meter (AgentCard::context_fill() estimate tokens and ContextMeterReading::estimated_percent) report a post-compaction estimate while compacted_unmeasured is true.",
    )
    .with_check("manual_compact", &[CheckWitness::PostCompactionEstimate]),
    ObservationElement::new(
        "live_figures.latest_fresh_input",
        "F6",
        Area::LiveFigures,
        "Projected card call split (AgentCard::call_split().fresh_input) reports the latest call's uncached input tokens.",
    )
    .with_check("context_fill", &[CheckWitness::LatestFreshInputTokens])
    .unsupported_if(ObservationUnsupportedReason::NoLiveContext),
    ObservationElement::new(
        "live_figures.latest_output_tokens",
        "F7",
        Area::LiveFigures,
        "Projected card call split (AgentCard::call_split().output) reports the latest call's output tokens.",
    )
    .with_check("context_fill", &[CheckWitness::LatestOutputTokens])
    .unsupported_if(ObservationUnsupportedReason::NoLiveContext),
    ObservationElement::new(
        "live_figures.latest_cache_read",
        "F8",
        Area::LiveFigures,
        "Projected card call split (AgentCard::call_split().cache_read) reports the latest call's cache-read tokens for the window bar.",
    )
    .with_check("context_fill", &[CheckWitness::LatestCacheReadTokens])
    .unsupported_if(ObservationUnsupportedReason::NoLiveContext),
    ObservationElement::new(
        "live_figures.latest_cache_write",
        "F9",
        Area::LiveFigures,
        "Projected card call split (AgentCard::call_split().cache_write) reports the latest call's cache-write tokens.",
    )
    .with_check("context_fill", &[CheckWitness::LatestCacheWriteTokens])
    .unsupported_if(ObservationUnsupportedReason::NoLiveContext),
    ObservationElement::new(
        "live_figures.session_token_totals",
        "F11",
        Area::LiveFigures,
        "Projected card context (AgentCard::context.tokens.session_usage) maintains cumulative session token totals.",
    )
    .with_check("context_fill", &[CheckWitness::SessionUsage]),
    ObservationElement::new(
        "live_figures.session_cache_hit",
        "F12",
        Area::LiveFigures,
        "Projected card context (AgentCard::context.tokens.session_usage.cache_hit_percent) yields the session's cache-hit percentage.",
    )
    .with_check("context_fill", &[CheckWitness::SessionCacheHitPct]),
    ObservationElement::new(
        "live_figures.prompt_cache_countdown",
        "F14",
        Area::LiveFigures,
        "Projected card cache clock (AgentCard::cache) carries a non-assumed (assumed == false) finite ceiling_secs and last_request_at for the prompt-cache expiry countdown.",
    )
    .with_check("context_fill", &[CheckWitness::PromptCacheClock]),
    ObservationElement::new(
        "live_figures.session_elapsed_times",
        "F17",
        Area::LiveFigures,
        "Projected card session context (AgentCard::context.cost) carries total_duration_ms and total_api_duration_ms.",
    )
    .with_check("context_fill", &[CheckWitness::SessionElapsed]),
    ObservationElement::new(
        "live_figures.session_lines_changed",
        "F18",
        Area::LiveFigures,
        "Projected card session context (AgentCard::context.cost) carries total_lines_added and total_lines_removed.",
    )
    .with_check("tool_progress", &[CheckWitness::SessionLinesChanged]),
    ObservationElement::new(
        "live_figures.live_session_cost",
        "F20",
        Area::LiveFigures,
        "Projected card cost (AgentCard::cost_usd) reports cumulative session dollars while the turn is still running.",
    )
    .with_check("context_fill", &[CheckWitness::RunningSessionCost]),
    ObservationElement::new(
        "live_figures.default_window_fill",
        "C29",
        Area::LiveFigures,
        "Projected row context fill (SidebarRow::context_fill().display_percent() and SidebarRow::context_window()) resolves via AgentSpec::default_context_window before the agent reports a window.",
    )
    .with_check("default_window_fill", &[CheckWitness::DefaultWindowFill])
    .unsupported_if(ObservationUnsupportedReason::NoDefaultContextWindow),
    // History (14)
    ObservationElement::new(
        "history.details_effort_tokens",
        "F25",
        Area::History,
        "Agent details (rimz agents show AgentReportEntry::stats) populate token totals from transcript EffortTokens without live session counters.",
    )
    .with_check("context_fill", &[CheckWitness::HistoryEffortTokens]),
    ObservationElement::new(
        "history.replay_finds_transcript",
        "F26",
        Area::History,
        "Replay (rimz agents history and SpendingCapability::session_transcript) resolves a previous conversation's transcript file on disk.",
    )
    .with_check("context_fill", &[CheckWitness::HistoryTranscriptPath]),
    ObservationElement::new(
        "history.replay_readable_messages",
        "F27",
        Area::History,
        "Replay (rimz agents history via read_transcript_messages) emits readable TranscriptMessage turns rather than raw tool records.",
    )
    .with_check("tool_progress", &[CheckWitness::HistoryReadableMessages]),
    ObservationElement::new(
        "history.stats_outside_rimz",
        "F29",
        Area::History,
        "rimz stats totals include sessions discovered directly from SpendingCapability::spending_sources outside RimZ.",
    )
    .with_check("outside_rimz_spend", &[CheckWitness::HistoryOutsideRimzSpend]),
    ObservationElement::new(
        "history.spend_project_origin",
        "F31",
        Area::History,
        "Workspace spend reports (WorkspaceSpendingCache via SpendParse::origin) attribute parsed session spend to its project or worktree.",
    )
    .with_check("spend_project_origin", &[CheckWitness::HistoryWorkspaceSpend]),
    ObservationElement::new(
        "history.historical_input_output",
        "F32",
        Area::History,
        "rimz stats historical windows (SpendWindow and stats JSON input/output fields) aggregate CachedEntry::{input, output}.",
    )
    .with_check("context_fill", &[CheckWitness::HistoryInputOutput]),
    ObservationElement::new(
        "history.historical_cache_reads",
        "F33",
        Area::History,
        "rimz stats historical totals and cache-hit share (SpendWindow::cache_read and cache_hit_percent) include CachedEntry::cache_read.",
    )
    .with_check("context_fill", &[CheckWitness::HistoryCacheReads]),
    ObservationElement::new(
        "history.historical_cache_writes",
        "F34",
        Area::History,
        "rimz stats spend windows and rimz agents show (EffortTokens::cache_write) count CachedEntry::cache_write tokens and their priced cost.",
    )
    .with_check("context_fill", &[CheckWitness::HistoryCacheWrites]),
    ObservationElement::new(
        "history.model_spend_dollars",
        "F36",
        Area::History,
        "rimz stats model breakdown (ModelJson::{model, usd} and the Models panel) shows estimated historical dollars by model.",
    )
    .with_check("context_fill", &[CheckWitness::HistoryModelSpendDollars]),
    ObservationElement::new(
        "history.fast_mode_pricing",
        "F37",
        Area::History,
        "rimz stats historical spend (CachedEntry::cost_usd priced from fast/has_speed) reflects fast-tier pricing separately from standard requests.",
    )
    .with_check("fast_mode_toggle", &[CheckWitness::HistoryFastModePricing]),
    ObservationElement::new(
        "history.spend_dedup",
        "F41",
        Area::History,
        "rimz stats totals deduplicate resumed, forked, or archived transcripts via CachedEntry::{message_id, request_id, dedup_key} without double-charging.",
    )
    .with_check("same_pane_fork", &[CheckWitness::HistorySpendDedup]),
    ObservationElement::new(
        "history.subagent_historical_spend",
        "F42",
        Area::History,
        "rimz stats totals and rimz agents show effort include subagent transcripts discovered through SpendingCapability::spending_sources.",
    )
    .with_check("native_subagent", &[CheckWitness::HistorySubagentSpend]),
    ObservationElement::new(
        "history.stats_tool_counts",
        "F43",
        Area::History,
        "rimz stats JSON (SpendWindow::{tool_calls, tools} on windows, models, and providers) reports historical named tool counts from CachedEntry::tool_calls.",
    )
    .with_check("tool_progress", &[CheckWitness::HistoryStatsToolCounts]),
    ObservationElement::new(
        "history.model_tokens_per_sec",
        "F44",
        Area::History,
        "rimz stats model and provider breakdowns (SpendWindow::tokens_per_sec and ModelJson::tokens_per_sec) show retrospective output tokens per second from CachedEntry::timing.",
    )
    .with_check("context_fill", &[CheckWitness::HistoryModelTokensPerSec]),
    // Account (13)
    ObservationElement::new(
        "account.provider_login_id",
        "F46",
        Area::Account,
        "rimz accounts (ProviderReport::account_id) displays the active provider login identifier.",
    )
    .with_check("account_status", &[CheckWitness::AccountId]),
    ObservationElement::new(
        "account.subscription_plan",
        "F47",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::plan) and rimz accounts (ProviderReport::{plan, plan_label}) show the subscription plan tier and name.",
    )
    .with_check("account_status", &[CheckWitness::AccountPlan])
    .unsupported_if(ObservationUnsupportedReason::NoAccountLoginSurface),
    ObservationElement::new(
        "account.billing_mode",
        "F49",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::metered) and rimz accounts (ProviderReport::metered) distinguish subscription metering from API-key billing.",
    )
    .with_check(
        "billing_mode",
        &[
            CheckWitness::AccountMetered(false),
            CheckWitness::AccountMetered(true),
        ],
    ),
    ObservationElement::new(
        "account.signed_out_status",
        "F51",
        Area::Account,
        "rimz accounts (ProviderReport::status) reports logged_out and SidebarProviderPanel::logged_in is false when the provider login is signed out.",
    )
    .with_check("signed_out", &[CheckWitness::AccountSignedOut])
    .unsupported_if(ObservationUnsupportedReason::NoAccountLoginSurface),
    ObservationElement::new(
        "account.five_hour_window",
        "F52",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts (ProviderReport::windows) expose the 5-hour RateLimitWindow usage and reset time.",
    )
    .with_check("account_status", &[CheckWitness::AccountFiveHourWindow]),
    ObservationElement::new(
        "account.weekly_window",
        "F53",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts (ProviderReport::windows) expose the weekly RateLimitWindow usage and reset time.",
    )
    .with_check("account_status", &[CheckWitness::AccountWeeklyWindow]),
    ObservationElement::new(
        "account.other_duration_windows",
        "F55",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts carry timed RateLimitWindow entries for monthly or other non-standard durations.",
    )
    .with_check(
        "other_rate_window",
        &[CheckWitness::AccountOtherDurationWindow],
    ),
    ObservationElement::new(
        "account.model_sub_limit",
        "F56",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts expose model-specific sub-limit windows carrying RateLimitWindow::scope.",
    )
    .with_check("model_sub_limit", &[CheckWitness::AccountModelSubLimit]),
    ObservationElement::new(
        "account.extra_credits",
        "F60",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::extra_credits) and rimz accounts (ProviderReport::extra_credits) show paid extra usage or prepaid credits.",
    )
    .with_check("extra_credits", &[CheckWitness::AccountExtraCredits]),
    ObservationElement::new(
        "account.gateway_spend_limit",
        "F61",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::windows) and rimz accounts show a durationless scoped RateLimitWindow for gateway spend limits apart from quota.",
    )
    .with_check(
        "gateway_spend_limit",
        &[CheckWitness::AccountGatewaySpendLimit],
    ),
    ObservationElement::new(
        "account.weekly_allowance_size",
        "F63",
        Area::Account,
        "rimz accounts (ProviderReport::capacity via resolve_plan_capacity) shows the plan's weekly allowance units and unit.",
    )
    .with_check("account_status", &[CheckWitness::AccountCapacity])
    .unsupported_if(ObservationUnsupportedReason::NoPlanCapacities),
    ObservationElement::new(
        "account.lapsed_subscription",
        "F66",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::entitlement) and rimz accounts (ProviderReport::entitlement) report Entitlement::Lapsed separately from signed-out status.",
    )
    .with_check(
        "lapsed_subscription",
        &[CheckWitness::AccountLapsedSubscription],
    ),
    ObservationElement::new(
        "account.credential_change_isolation",
        "F69",
        Area::Account,
        "Projected provider panel (SidebarProviderPanel::account_key and SidebarProviderPanel::windows) excludes readings from a prior account_key or before the credential-change floor.",
    )
    .with_check("credential_switch", &[CheckWitness::AccountCredentialSwitch]),
    // Asks (26)
    ObservationElement::new(
        "asks.waiting_clears",
        "S64",
        Area::Asks,
        "Projected card status (AgentCard::status) leaves waiting and AgentCard::open_ask becomes none once the native prompt is gone.",
    )
    .with_check("ask_answered", &[CheckWitness::WaitingAskCleared]),
    ObservationElement::new(
        "asks.permission_waiting",
        "A1",
        Area::Asks,
        "Projected card status (AgentCard::status) becomes waiting when a tool permission ask blocks the turn.",
    )
    .with_check(
        "permission_waiting",
        &[CheckWitness::Status(AgentStatus::Waiting)],
    ),
    ObservationElement::new(
        "asks.shell_permission_listed",
        "A2",
        Area::Asks,
        "A shell-command permission prompt appears in rimz asks (AskJsonView with kind permission) and sets AgentCard::status to waiting.",
    )
    .with_check(
        "permission_waiting",
        &[CheckWitness::WaitingWithListedBlockingAsk(
            AskKind::Permission,
        )],
    ),
    ObservationElement::new(
        "asks.edit_permission_listed",
        "A3",
        Area::Asks,
        "A file-edit permission prompt appears in rimz asks (AskJsonView with kind permission) and sets AgentCard::status to waiting.",
    )
    .with_check(
        "edit_permission",
        &[CheckWitness::WaitingWithListedBlockingAsk(
            AskKind::Permission,
        )],
    ),
    ObservationElement::new(
        "asks.network_permission_listed",
        "A4",
        Area::Asks,
        "A network-access permission prompt appears in rimz asks (AskJsonView with kind permission) and sets AgentCard::status to waiting.",
    )
    .with_check(
        "network_permission",
        &[CheckWitness::WaitingWithListedBlockingAsk(
            AskKind::Permission,
        )],
    ),
    ObservationElement::new(
        "asks.auto_review_settles",
        "A11",
        Area::Asks,
        "Matching AgentContext::permission_settle clears a pending auto-reviewed approval so AgentCard::status leaves waiting without ending the turn.",
    )
    .except(&["claude", "antigravity"])
    .with_check(
        "auto_review_permission",
        &[CheckWitness::AutoReviewPermissionSettled],
    )
    .unsupported_if(ObservationUnsupportedReason::NoAutoReviewPermission),
    ObservationElement::new(
        "asks.plan_approval_waiting",
        "A14",
        Area::Asks,
        "A plan-approval prompt sets AgentCard::status to waiting and appears in rimz asks with kind plan_approval.",
    )
    .with_check(
        "plan_approval",
        &[CheckWitness::WaitingWithListedBlockingAsk(
            AskKind::PlanApproval,
        )],
    )
    .unsupported_if(ObservationUnsupportedReason::NoPlanApprovalAsk),
    ObservationElement::new(
        "asks.question_waiting",
        "A17",
        Area::Asks,
        "Projected card status (AgentCard::status) becomes waiting when a user question blocks the turn.",
    )
    .with_check(
        "question_waiting",
        &[CheckWitness::Status(AgentStatus::Waiting)],
    )
    .unsupported_if(ObservationUnsupportedReason::NoQuestionAsk),
    ObservationElement::new(
        "asks.question_context_shown",
        "A18",
        Area::Asks,
        "rimz asks show (OpenAskDetail::context and questions) presents the full question and preceding assistant message.",
    )
    .with_check(
        "question_waiting",
        &[CheckWitness::ListedQuestionWithContext],
    )
    .unsupported_if(ObservationUnsupportedReason::NoQuestionAsk),
    ObservationElement::new(
        "asks.question_options_shown",
        "A19",
        Area::Asks,
        "rimz asks show (AskQuestion::options) presents each option's label and description outside the pane.",
    )
    .with_check(
        "question_waiting",
        &[CheckWitness::ListedQuestionWithDescribedOption],
    )
    .unsupported_if(ObservationUnsupportedReason::NoQuestionAsk),
    ObservationElement::new(
        "asks.multi_select_marked",
        "A21",
        Area::Asks,
        "rimz asks show --json (AskQuestionJson::multi_select from AskQuestion::multi_select) marks a multi-select question.",
    )
    .with_check(
        "multi_question",
        &[CheckWitness::ListedQuestionMultiSelect],
    )
    .unsupported_if(ObservationUnsupportedReason::NoQuestionAsk),
    ObservationElement::new(
        "asks.extra_questions_count",
        "A22",
        Area::Asks,
        "Projected card extra-question count (AgentCard::extra_questions) reports the additional questions when several are asked at once.",
    )
    .with_check("multi_question", &[CheckWitness::QuestionExtraCount])
    .unsupported_if(ObservationUnsupportedReason::NoQuestionAsk),
    ObservationElement::new(
        "asks.queued_questions_listed",
        "A23",
        Area::Asks,
        "Projected card queued asks (AgentCard::queued_asks) and rimz asks (delivery async) list non-blocking questions while work continues.",
    )
    .with_check("queued_questions", &[CheckWitness::RunningWithQueuedAsks])
    .unsupported_if(ObservationUnsupportedReason::NoQueuedQuestions),
    ObservationElement::new(
        "asks.plain_reply_not_ask",
        "A25",
        Area::Asks,
        "A plain final reply settles AgentCard::status to success with AgentCard::open_ask none rather than opening a question.",
    )
    .with_check("turn_ends", &[CheckWitness::SuccessWithoutOpenAsk]),
    ObservationElement::new(
        "asks.unrelated_tool_keeps_ask",
        "A45",
        Area::Asks,
        "Projected card status (AgentCard::status) stays waiting with AgentCard::open_ask intact when a tool with a different native_key completes.",
    )
    .with_check(
        "unrelated_tool_wait",
        &[CheckWitness::WaitingAskKeptAfterUnrelatedTool],
    ),
    ObservationElement::new(
        "asks.pane_answers_recorded",
        "A47",
        Area::Asks,
        "Conversation history (rimz transcript reading TranscriptEntry::answers) records answers given to native prompts in the pane.",
    )
    .with_check("ask_answered", &[CheckWitness::RecordedAskAnswer]),
    ObservationElement::new(
        "asks.error_retires_ask",
        "A50",
        Area::Asks,
        "Projected card status (AgentCard::status) leaves waiting for failed or paused and clears AgentCard::open_ask when a provider error ends the turn.",
    )
    .with_check(
        "error_retires_ask",
        &[CheckWitness::AskRetiredByErrorWithStatusIn(&[
            AgentStatus::Failed,
            AgentStatus::Paused,
        ])],
    ),
    ObservationElement::new(
        "asks.parked_keeps_ask",
        "A51",
        Area::Asks,
        "Projected card status (AgentCard::status) stays waiting with AgentCard::open_ask intact when a turn parks on background work.",
    )
    .with_check(
        "parked_keeps_ask",
        &[CheckWitness::WaitingAskKeptAfterParkedTurnEnd],
    ),
    ObservationElement::new(
        "asks.resume_clears_stale_ask",
        "A55",
        Area::Asks,
        "Resuming a session clears any prior native ask so AgentCard::status is idle and AgentCard::open_ask is none.",
    )
    .with_check("resume_clears_ask", &[CheckWitness::AskRetiredByResume]),
    ObservationElement::new(
        "asks.child_permission_attributed",
        "A57",
        Area::Asks,
        "A child permission sets SidebarSubAgent::status to waiting on the child row and attaches AgentCard::delegated_wait to the parent card.",
    )
    .with_check("child_permission", &[CheckWitness::ChildWaitingDelegated])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "asks.child_question_ask_id",
        "A58",
        Area::Asks,
        "A child's open question is listed and resolvable in rimz asks by its own OpenAsk::id (AskJsonView::ask_id).",
    )
    .with_check("child_question", &[CheckWitness::ChildQuestionListed])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "asks.untrusted_folder_guidance",
        "A65",
        Area::Asks,
        "Folder-trust inspection (rimz trust and launcher::trust::preflight from FolderTrust) reports undecided or restricted trust and where to answer.",
    )
    .with_check("untrusted_folder", &[CheckWitness::UntrustedFolderGuidance]),
    ObservationElement::new(
        "asks.hook_trust_consent",
        "A67",
        Area::Asks,
        "Untrusted hooks (BirthLoginErr::HooksUntrusted) surface in launcher::trust::preflight_hooks, rimz accounts, and rimz doctor with the consent prompt remedy.",
    )
    .except(&["claude", "antigravity"])
    .with_check("untrusted_hooks", &[CheckWitness::HooksUntrustedWithRemedy]),
    ObservationElement::new(
        "asks.detail_free_question_waits",
        "A72",
        Area::Asks,
        "Projected card status (AgentCard::status) becomes waiting on a question AwaitingInput even when AgentCard::ask_detail is none.",
    )
    .with_check(
        "detail_free_question",
        &[CheckWitness::WaitingDetailFreeQuestion],
    )
    .unsupported_if(ObservationUnsupportedReason::NoQuestionAsk),
    ObservationElement::new(
        "asks.permission_tool",
        "A73",
        Area::Asks,
        "Projected waiting card permission tool (AgentCard::permission_tool()) surfaces the tool name (and optional target) for a blocking permission ask.",
    )
    .with_check(
        "permission_waiting",
        &[
            CheckWitness::Status(AgentStatus::Waiting),
            CheckWitness::PermissionTool,
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::NoPermissionTool),
    ObservationElement::new(
        "asks.plan_body",
        "A74",
        Area::Asks,
        "Projected waiting card plan excerpt (AgentCard::plan_excerpt()) surfaces the bounded plan summary for a blocking plan-approval ask.",
    )
    .with_check(
        "plan_approval",
        &[
            CheckWitness::Status(AgentStatus::Waiting),
            CheckWitness::PlanBody,
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::NoPlanBody),
    // Subagents (23; B10, B21, B30 reach no surface)
    ObservationElement::new(
        "subagents.child_appears_at_start",
        "B1",
        Area::Subagents,
        "Starting a native child adds a SidebarSubAgent entry (provider_native: true) under the parent's AgentCard::sub_agents.",
    )
    .with_check(
        "native_subagent",
        &[CheckWitness::NativeChildStatus(AgentStatus::Running)],
    )
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_settles_on_stop",
        "B2",
        Area::Subagents,
        "Stopping a native child moves its SidebarSubAgent::status out of running to success or failed.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildSettled])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.interrupted_child_stops",
        "B3",
        Area::Subagents,
        "An interrupted native child leaves SidebarSubAgent::status running rather than staying active on the parent card.",
    )
    .with_check(
        "interrupted_subagent",
        &[CheckWitness::InterruptedNativeChildStopped],
    )
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_name_or_type",
        "B4",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::name) shows the adapter-reported child name or type rather than a degraded id placeholder.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildNamed])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_task_description",
        "B5",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::description) displays the brief or task description the child was asked to run.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildDescription])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_model",
        "B6",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::model) displays the child's active model.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildModel])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_effort",
        "B7",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::effort) displays the child's reasoning effort.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildEffort])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_own_tokens",
        "B9",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::tokens) reports the child's own window or run tokens separately from the parent card.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildTokens])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_lifecycle_states",
        "B12",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::{status, phase, compacting}) reflects working, waiting, compacting, parked, and finished states.",
    )
    .with_check(
        "child_lifecycle_states",
        &[
            CheckWitness::NativeChildWorking,
            CheckWitness::NativeChildStatus(AgentStatus::Waiting),
            CheckWitness::NativeChildCompacting,
            CheckWitness::NativeChildParked,
            CheckWitness::NativeChildSettled,
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_stop_outcome",
        "B13",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::status) distinguishes failed from success according to SubagentStopped::errored.",
    )
    .with_check(
        "child_stop_outcome",
        &[
            CheckWitness::NativeChildStatus(AgentStatus::Success),
            CheckWitness::NativeChildStatus(AgentStatus::Failed),
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_tool_credit",
        "B18",
        Area::Subagents,
        "Child tool events advance SidebarSubAgent::last_activity and phase on the child without adding to the parent's AgentCard::tool_calls.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildToolActivity])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_compacting_isolated",
        "B20",
        Area::Subagents,
        "Child compaction sets SidebarSubAgent::compacting to true on the child row while leaving the parent's AgentCard::compacting false.",
    )
    .with_check(
        "child_compaction",
        &[CheckWitness::NativeChildCompactingIsolated],
    )
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.replayed_turn_deduped",
        "B24",
        Area::Subagents,
        "Spend aggregation (rimz stats and rimz agents show effort via CachedEntry::dedup_key) deduplicates replayed parent turns instead of billing them again as child work.",
    )
    .with_check("subagent_turn_dedup", &[CheckWitness::SubagentTurnDedup]),
    ObservationElement::new(
        "subagents.child_dollar_cost",
        "B25",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::cost_usd) reports the native child's own cumulative dollar cost.",
    )
    .with_check("native_subagent", &[CheckWitness::NativeChildCost])
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildCost),
    ObservationElement::new(
        "subagents.parent_parked_on_child",
        "B26",
        Area::Subagents,
        "Parent card projects AgentCard::status running with AgentCard::phase parked when TurnEnded parks on running background work.",
    )
    .with_check("parent_parked_child", &[CheckWitness::ParentParkedRunning]),
    ObservationElement::new(
        "subagents.parked_parent_settles",
        "B27",
        Area::Subagents,
        "A parked parent card leaves AgentCard::phase parked to resume active work or settle out of running when background work finishes.",
    )
    .with_check("parent_parked_child", &[CheckWitness::ParentLeftParked]),
    ObservationElement::new(
        "subagents.background_shells_listed",
        "B29",
        Area::Subagents,
        "Projected card background shells (AgentCard::background_shells) list each running command with its label and started_at timestamp.",
    )
    .with_check("background_shells", &[CheckWitness::BackgroundShellListed])
    .unsupported_if(ObservationUnsupportedReason::NoBackgroundShells),
    ObservationElement::new(
        "subagents.background_shell_removed",
        "B31",
        Area::Subagents,
        "Exiting or killed background commands are removed from AgentCard::background_shells on Finished or authoritative Snapshot reports.",
    )
    .with_check("background_shells", &[CheckWitness::BackgroundShellRemoved])
    .unsupported_if(ObservationUnsupportedReason::NoBackgroundShells),
    ObservationElement::new(
        "subagents.background_script_shown",
        "B35",
        Area::Subagents,
        "Long-running code-mode scripts appear in AgentCard::shown_scripts and yield to AgentCard::open_ask when held by a script ask.",
    )
    .with_check(
        "background_script",
        &[
            CheckWitness::BackgroundScriptShown,
            CheckWitness::BackgroundScriptYieldsToOpenAsk,
        ],
    )
    .unsupported_if(ObservationUnsupportedReason::NoBackgroundScripts),
    ObservationElement::new(
        "subagents.heading_count_and_cost",
        "B46",
        Area::Subagents,
        "Parent card subagent list (AgentCard::sub_agents) supplies both the heading's child count and summed SidebarSubAgent::cost_usd.",
    )
    .with_check("native_subagent", &[CheckWitness::SubagentHeadingCountAndCost]),
    ObservationElement::new(
        "subagents.child_compaction_count",
        "B47",
        Area::Subagents,
        "Nested child row (SidebarSubAgent::compaction_count) increments on each completed child compaction while the child works.",
    )
    .with_check(
        "child_compaction",
        &[CheckWitness::NativeChildCompactionCount],
    )
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_clears_parent_wait",
        "B48",
        Area::Subagents,
        "A child ToolUsed carrying the parent open ask's native_key clears the parent's AgentCard::open_ask and moves AgentCard::status out of waiting.",
    )
    .with_check(
        "child_clears_wait",
        &[CheckWitness::ParentWaitClearedByChild],
    )
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildLifecycle),
    ObservationElement::new(
        "subagents.child_reported_outcome",
        "B49",
        Area::Subagents,
        "A provider-native subagent's provider-reported stop outcome (succeeded, failed, or cancelled) projects to SidebarSubAgent::outcome without inventing one on stalled or inferred stops.",
    )
    .with_check(
        "interrupted_subagent",
        &[CheckWitness::NativeChildOutcome(SubagentOutcome::Cancelled)],
    )
    .unsupported_if(ObservationUnsupportedReason::NoNativeChildOutcome),
    // Control (1)
    ObservationElement::new(
        "control.interrupt_confirmed",
        "C14",
        Area::Control,
        "Projected card status (AgentCard::status) settles to idle when LifecycleSignal::TurnInterrupted or TurnSettleOutcome::Interrupted confirms an interrupt.",
    )
    .with_check(
        "denial_vs_interrupt",
        &[CheckWitness::IdleAfterTurnInterrupted],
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
mod tests;
