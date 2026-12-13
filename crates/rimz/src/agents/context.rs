//! Agent-agnostic, session-scoped context enrichment.
//!
//! [`AgentContext`] is the normalized shape for the rich, high-frequency
//! per-session data an agent publishes out of band — Claude's statusline,
//! Codex's rollout tail plus app-server metadata, and future provider surfaces.
//! It is sidecar enrichment, not durable store truth. Most fields are
//! render-only; turn-error, turn-settle, permission-settle, and native-attention
//! markers also feed the shared status projection so read paths agree about
//! hookless state. Each agent integration produces it from its own transport or local refresh via
//! [`super::AgentDefinition`]; lifecycle hooks also keep the current turn's
//! confirmed message openers here so an agent-authored send can retain exact
//! reply causality. Storage ([`crate::store::agent_context`]) and the snapshot
//! fold-in stay transport-agnostic; provider-specific wire fields normalize
//! into these shared slots before either layer sees them.

use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::ids::{AgentSessionId, MessageId};

use super::LocalContextRefresh;
use super::definition::AgentSpec;

pub mod reading;
pub mod record;

/// Retention of the newest request that wrote prompt-cache tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheWriteRetention {
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "unsplit")]
    Unsplit,
}

/// Billing classification used for provider prompt-cache defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignIn {
    Subscription,
    ApiKey,
}

impl SignIn {
    /// The sign-in key used by prompt-cache settings and static-policy labels.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Subscription => "subscription",
            Self::ApiKey => "api-key",
        }
    }
}

/// A prompt cache's static lifetime, as an adapter declares it or `[harness.prompt_cache_ttl]`
/// sets it. Only [`Self::For`] gives RimZ a clock to time pings, idle compaction, hand-off
/// withdrawal, and the card's countdown against. Under the other two the card alone gets a
/// display-only assumed hour (`CacheClock::assumed`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptCacheLifetime {
    /// No lifetime to time against: the cache is absent, or expires on no clock RimZ can predict.
    Off,
    /// The cache never goes cold.
    Infinite,
    /// The cache goes cold this long after the agent's last request.
    For(std::time::Duration),
}

impl PromptCacheLifetime {
    /// Finite lifetime span, or `None` for [`Self::Off`] and [`Self::Infinite`].
    pub const fn span(self) -> Option<std::time::Duration> {
        match self {
            Self::For(duration) => Some(duration),
            Self::Off | Self::Infinite => None,
        }
    }
}

impl std::fmt::Display for PromptCacheLifetime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("off"),
            Self::Infinite => f.write_str("infinite"),
            Self::For(duration) => {
                f.write_str(&crate::utils::time::format_duration_compact(*duration))
            }
        }
    }
}

/// One rich-context reading paired with the provider session that owns it.
#[derive(Clone, Debug, PartialEq)]
pub struct ContextObservation {
    pub agent_id: AgentSessionId,
    pub context: AgentContext,
    /// The provider reports its foreground turn idle with no tracked background
    /// tasks or pending confirmation (native subagents may still be running):
    /// the statusline feed appends a rest report (`PROVIDER_REST_EVENT`) that
    /// the hook drainer decides in log order, interrupting an open turn,
    /// finishing a parked turn when the report also rules out live native
    /// subagents, and emptying listed background shells when newer than the
    /// row's last activity.
    pub provider_at_rest: bool,
    pub provider_permission_pending: Option<bool>,
    /// This observation read its provider's turn-error source (for example, a
    /// readable transcript tail), so `context.turn_error == None` clears a
    /// stored marker instead of keeping it.
    pub turn_error_observed: bool,
}

impl ContextObservation {
    pub(super) fn new(agent_id: impl Into<AgentSessionId>, context: AgentContext) -> Option<Self> {
        let agent_id = agent_id.into();
        (!agent_id.as_str().trim().is_empty()).then_some(Self {
            agent_id,
            context,
            provider_at_rest: false,
            provider_permission_pending: None,
            turn_error_observed: false,
        })
    }
}

/// Cache identity for account facts exposed by an agent adapter.
///
/// Most agents authenticate one provider per agent kind. Multi-provider agents
/// use `SubProvider` so a provider or region switch cannot reuse another
/// account's usage reading.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderAccountScope {
    #[default]
    KindWide,
    SubProvider {
        provider: String,
        variant: String,
    },
}

impl ProviderAccountScope {
    pub fn sub_provider(provider: impl Into<String>, variant: impl Into<String>) -> Self {
        Self::SubProvider {
            provider: provider.into(),
            variant: variant.into(),
        }
    }

    pub fn is_kind_wide(&self) -> bool {
        matches!(self, Self::KindWide)
    }

    pub(super) fn sub_provider_parts(&self) -> Option<(&str, &str)> {
        match self {
            Self::SubProvider { provider, variant } => Some((provider, variant)),
            Self::KindWide => None,
        }
    }
}

/// Rich per-session enrichment that has no first-class home on
/// [`crate::agents::AgentState`]. Attached whole as `AgentState.context` and
/// dropped whole when the session ends. The record is identity-free — the
/// session it belongs to is the key it is filed under, never a field here, so
/// the two cannot drift. Overlapping scalars (`model`, `effort`) are carried
/// too: the statusline reports them more precisely than the transcript tail,
/// and a future renderer can prefer them for display.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentContext {
    /// Which agent kind produced this record. Stamped from the ingest `--source`
    /// tag or merge path, not parsed from provider payload content.
    pub source: String,
    /// Human-readable session or provider thread name. Claude fills this from
    /// the user-set session name (`--name` / `/rename`); Codex fills it from
    /// its local session index and app-server thread `name`. Absent until named,
    /// so a renderer prefers it over the task definition only when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    /// Short provider-owned thread summary. Codex fills this from app-server
    /// `thread/read` / `thread/list` `preview`, and Kimi uses the `state.json`
    /// title. Renderers use it for the activity description when no session
    /// name is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_display_name: Option<String>,
    /// Provider of the session's selected model (`ctx.model.provider` on Pi), separate from the
    /// physical provider that answered (`sub_provider`) when a virtual router answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    /// Backing provider credential key last reported by a delegated session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The provider's live fast-mode reading; absent until observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_style: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vim_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exceeds_200k_tokens: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<AgentCost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_cache_write: Option<CacheWriteRetention>,
    /// The provider's own record of the main conversation's latest request, read from its
    /// transcript (Claude's `api-request` entries). `AgentState::last_request_at` prefers it
    /// while no newer request input has landed since, and falls back to the hook estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_request_at: Option<Timestamp>,
    /// The latest rest with no `Stop` that the provider's own records showed, kept past the
    /// markers that showed it: a later prompt clears an interruption or a turn-ending error,
    /// and a statusline reading replaces the context without them. See
    /// [`latest_unstopped_rest`](Self::latest_unstopped_rest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unstopped_rest_at: Option<Timestamp>,
    /// Provider-reported occupancy after compaction, before a measured call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_compaction_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<AgentTokenUsage>,
    /// Local catalog facts; retained across rich refreshes and ignored after a model switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context_limits: Option<ModelContextLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limits: Option<AgentRateLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<AgentPullRequest>,
    /// The provider account/plan this session authenticates against. Account-
    /// scoped, not session-scoped, so the sidebar's provider dashboard reads it
    /// from the freshest session of each kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AgentAccount>,
    /// Messages whose confirmed delivery opened the current turn. Lifecycle
    /// hooks replace this on every turn start; enqueue reads it to preserve
    /// exact inter-agent reply causality.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_opened_by: Vec<MessageId>,
    /// A turn that died on a provider API error, detected from a provider hook
    /// or transcript/rollout tail. Status-projection marker: the projection
    /// reads it to refine a falsely-`running` row, a `waiting` row whose turn
    /// ended, or a same-turn `failed` row into `paused`/`failed` with the
    /// provider's reason. The marker itself never reaches the event log. It
    /// self-clears once a newer hook event advances `last_activity` past
    /// [`AgentTurnError::at`], or once the rollup's `turn_started_at` proves
    /// the marker belongs to a prior turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error: Option<AgentTurnError>,
    /// How the current turn came to rest when it fired no `Stop` hook to
    /// record its end. Status-projection marker like
    /// [`turn_error`](Self::turn_error) and self-clearing the same way: the
    /// projection settles a falsely-active row to the outcome's status while
    /// the marker postdates `last_activity`, and a newer prompt advancing
    /// `last_activity` past it drops the row back to its lifecycle status.
    /// It never reaches the event log; effective-status consumers can use it
    /// to complete a turn wait, unlike supervised runs' durable run records.
    /// Before storing a settle from a new source, audit every reader of
    /// `AgentContext::settle`: `AgentState::soft_compact_in_flight` reads it
    /// without `settled_outcome`, so an `Interrupted` settle on a resting row
    /// withdraws an owed compaction continue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle: Option<TurnSettle>,
    /// The asking Code Mode cell's terminal result, keyed to the permission ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_settle: Option<PermissionSettle>,
    /// Observation `last_activity` of an open local-session `Waiting`
    /// observation recorded by the sidebar producer (`record_wait_observed`).
    /// Omitted when absent, preserved across non-producer sidecar writes
    /// unless a write clears a waiting settle, and cleared at release writes;
    /// readers see it as a `NativeWait` resting marker while it postdates any
    /// stored `settle` (`Self::resting_marker`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_observed_at: Option<Timestamp>,
    /// Latest hookless wait-release timestamp stamped by
    /// [`crate::store::agent_context::update_record`]: either the observation
    /// time of a sidecar write that ended a waiting settle (`NativeWait` or
    /// `PlanProposed`), or the sidebar producer's pass time when a watched
    /// local-session `Waiting` observation ended (`record_wait_release`).
    /// Both release paths clear `wait_observed_at` in the same write. Carried
    /// monotonically across writes and read by `quiet_since` to restart the
    /// shared silence clock when a wait clears without a hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_released_at: Option<Timestamp>,
    /// When the producer observed this record. Snapshot liveness comes from
    /// the rollup row; a sidecar without a surviving row is not joined.
    pub observed_at: Timestamp,
}

/// Provider catalog facts for one model, independent of the session's reported window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelContextLimits {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_percent: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_compact_limit: Option<u64>,
}

/// Why a turn came to rest without a `Stop` hook to record its end. A provider
/// tail yields at most one resting outcome per turn, so the outcomes are
/// mutually exclusive and travel as one marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnSettleOutcome {
    /// The turn finished cleanly — Codex's `/review` runs in review mode and
    /// closes on a `task_complete` without a `Stop`. Settles a running row to
    /// `success` instead of letting the stall window misread a finished review
    /// as failed.
    Complete,
    /// A completed planning turn rests on the provider's native plan selector.
    /// Settles a running row to `waiting`.
    PlanProposed,
    /// A provider status channel, validated local transcript, or producer-recorded
    /// local-session wait observation (`AgentContext::wait_observed_at`) reports a
    /// native input dialog. Settles a running row to `waiting` as a display-only
    /// attention edge: it creates no durable ask and the provider pane remains
    /// the answer surface.
    NativeWait,
    /// The turn was interrupted with no result — Codex writes `turn_aborted`
    /// for `/clear` mid-turn and Esc. Settles a running or waiting row to
    /// `idle`, including a native ask that Esc cancelled without a hook.
    Interrupted,
}

/// One resting-turn marker: the outcome and the instant the provider proved it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSettle {
    pub at: Timestamp,
    pub outcome: TurnSettleOutcome,
}

/// Proof that the cell asking for permission finished after that ask arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSettle {
    pub ask_since: Timestamp,
    pub at: Timestamp,
}

impl PermissionSettle {
    /// Whether this proof closes the ask that arrived at `since`.
    pub(super) fn answers(self, since: Timestamp) -> bool {
        self.ask_since == since && self.at > since
    }
}

impl TurnSettle {
    pub fn new(at: Timestamp, outcome: TurnSettleOutcome) -> Self {
        Self { at, outcome }
    }
}

impl Default for AgentContext {
    fn default() -> Self {
        Self {
            source: String::new(),
            session_name: None,
            session_preview: None,
            model_id: None,
            model_display_name: None,
            model_provider: None,
            sub_provider: None,
            effort: None,
            fast: None,
            thinking_enabled: None,
            output_style: None,
            vim_mode: None,
            agent_version: None,
            exceeds_200k_tokens: None,
            cost: None,
            last_cache_write: None,
            recorded_request_at: None,
            unstopped_rest_at: None,
            post_compaction_tokens: None,
            tokens: None,
            model_context_limits: None,
            rate_limits: None,
            pr: None,
            account: None,
            turn_opened_by: Vec::new(),
            turn_error: None,
            settle: None,
            permission_settle: None,
            wait_observed_at: None,
            wait_released_at: None,
            observed_at: Timestamp::UNIX_EPOCH,
        }
    }
}

impl AgentContext {
    pub fn new(source: &str, observed_at: Timestamp) -> Self {
        Self {
            source: source.to_owned(),
            observed_at,
            ..Self::default()
        }
    }

    /// The latest instant the provider's own records showed the main turn at rest with no
    /// `Stop`: an interruption or completion marker, or a turn-error marker (Claude, the one
    /// kind recording request starts, writes one only as its turn ends: an API error's death
    /// certificate or a turn-ending denial), or the stored one those markers left behind. A
    /// request record before it belongs to a turn already over, so it never counts for a
    /// later prompt that restamps a turn the fold still reads open.
    pub fn latest_unstopped_rest(&self) -> Option<Timestamp> {
        let settled = self
            .settle
            .filter(|settle| {
                matches!(
                    settle.outcome,
                    TurnSettleOutcome::Interrupted | TurnSettleOutcome::Complete
                )
            })
            .map(|settle| settle.at);
        let errored = self.turn_error.as_ref().map(|error| error.at);
        self.unstopped_rest_at.max(settled).max(errored)
    }

    /// Whether the stored settle marker is a waiting outcome (`NativeWait` or
    /// `PlanProposed`).
    pub(crate) fn has_waiting_settle(&self) -> bool {
        self.settle.is_some_and(|settle| {
            matches!(
                settle.outcome,
                TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed
            )
        })
    }

    /// The resting-turn marker a reader sees: `NativeWait` at
    /// `wait_observed_at` when `settle` is absent or earlier than it,
    /// otherwise the stored `settle`. `wait_released_at` takes no part here:
    /// releases clear `wait_observed_at` at the write.
    pub(crate) fn resting_marker(&self) -> Option<TurnSettle> {
        if let Some(observed_at) = self.wait_observed_at
            && self.settle.is_none_or(|settle| settle.at < observed_at)
        {
            return Some(TurnSettle::new(observed_at, TurnSettleOutcome::NativeWait));
        }
        self.settle
    }

    pub(in crate::agents) fn post_compaction_estimate_reading(
        &self,
    ) -> Option<reading::ContextReading> {
        self.tokens
            .as_ref()
            .and_then(AgentTokenUsage::reading)
            .filter(|reading| reading.is_estimate())
            .or_else(|| {
                self.post_compaction_tokens.map(|tokens| {
                    reading::ContextReading::post_compaction_estimate(
                        reading::Occupancy::tokens(tokens),
                        self.observed_at,
                    )
                })
            })
    }

    pub(crate) fn set_reading_observed_at(&mut self, observed_at: Timestamp) {
        if let Some(tokens) = self.tokens.as_mut() {
            tokens.set_reading_observed_at(observed_at);
        }
    }
}

/// What an out-of-band context refresh is handed to work from. The caller has
/// already resolved the runtime and read the prior sidecar, so the adapter only
/// reads its own provider source.
pub struct SessionContextInput<'a> {
    /// The env the provider home resolves from; the ambient env for the default account.
    pub login_env: &'a std::collections::BTreeMap<String, String>,
    /// The provider's own session id, the key the sidecar is filed under.
    pub session_id: &'a str,
    /// The session's current model id, when the launcher knows one.
    pub model: Option<&'a str>,
    /// An embedded provider server's base URL, for adapters whose plugin
    /// reports one on its lifecycle envelope.
    pub server_url: Option<&'a str>,
    /// The sidecar as last written, so an adapter can throttle its expensive
    /// read and diff against what is already stored.
    pub prior: Option<&'a record::AgentContextRecord>,
    /// The shared price book, for adapters that fold cost while refreshing.
    pub pricing_cache_path: &'a Path,
    /// This session's warm broker socket, for adapters that host one.
    pub broker_socket: Option<&'a Path>,
}

/// The write intent one out-of-band refresh produced. Read-only: the adapter
/// performs no store I/O, and the caller owns every write and the sidebar
/// wakeup.
#[derive(Default)]
pub struct SessionContextRefresh {
    /// Local-source intent, applied through `merge_local_context`.
    pub local: Option<LocalContextRefresh>,
    /// A rich out-of-band reading, folded onto the record through
    /// [`ContextCapability::merge_session_context`](super::capabilities::ContextCapability::merge_session_context).
    pub observed: Option<AgentContext>,
    /// Provider account usage read during the same pass, with the identity of
    /// the credentials it was read under.
    pub realtime_usage: Option<(
        crate::agents::AccountUsageIdentity,
        crate::AccountUsageSnapshot,
    )>,
}

/// Explicit update for one optional local-context field.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum FieldPatch<T> {
    /// Preserve the value already stored by another producer.
    #[default]
    Keep,
    /// Replace the stored value.
    Set(T),
    /// Remove the stored value.
    Clear,
}

impl<T> FieldPatch<T> {
    fn apply(self, target: &mut Option<T>) {
        match self {
            Self::Keep => {}
            Self::Set(value) => *target = Some(value),
            Self::Clear => *target = None,
        }
    }

    pub(super) fn is_keep(&self) -> bool {
        matches!(self, Self::Keep)
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn as_set(&self) -> Option<&T> {
        match self {
            Self::Set(value) => Some(value),
            Self::Keep | Self::Clear => None,
        }
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn into_set(self) -> Option<T> {
        match self {
            Self::Set(value) => Some(value),
            Self::Keep | Self::Clear => None,
        }
    }
}

/// Merge policy for token readings from a machine-local source.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum LocalTokenPatch {
    /// Preserve the stored token reading.
    #[default]
    Keep,
    /// Accept a new gauge unless it is the fresh-zero sentinel or carries no
    /// occupancy, preserving an established gauge and its exact provider-reported
    /// window in that case; merge cumulative session counters independently of
    /// current occupancy.
    PreserveEstablished(Option<AgentTokenUsage>),
    /// Replace current-call occupancy while retaining monotonic session totals.
    ReplaceCurrentPreservingSession(Option<AgentTokenUsage>),
}

/// Fields one local transcript, rollout, or telemetry refresh may update.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalContextPatch {
    pub session_name: FieldPatch<String>,
    pub session_preview: FieldPatch<String>,
    pub model_id: FieldPatch<String>,
    pub model_display_name: FieldPatch<String>,
    pub effort: FieldPatch<String>,
    pub fast: FieldPatch<bool>,
    pub tokens: LocalTokenPatch,
    pub model_context_limits: FieldPatch<ModelContextLimits>,
    pub cost: FieldPatch<AgentCost>,
    pub last_cache_write: FieldPatch<CacheWriteRetention>,
    pub recorded_request_at: FieldPatch<Timestamp>,
    pub post_compaction_tokens: FieldPatch<u64>,
    pub turn_error: FieldPatch<AgentTurnError>,
    pub settle: FieldPatch<TurnSettle>,
    pub permission_settle: FieldPatch<PermissionSettle>,
    /// A `Set` turn error or settle lands only when its `at` is newer than the
    /// stored marker's: for a source that rereads markers another producer may
    /// already have stamped later (Claude's `StopFailure` is stamped at decode).
    pub markers_advance: bool,
    /// Model fields (`model_id`, `model_display_name`, `effort`) apply only
    /// while no rich-context push (`AgentContextRecord::rich_observed_at`) has
    /// landed on the record: once a statusline reports for the session, it
    /// owns the model and this local patch leaves those fields alone.
    pub model_yields_to_rich: bool,
}

impl LocalContextPatch {
    pub(crate) fn authoritative_current() -> Self {
        Self {
            tokens: LocalTokenPatch::PreserveEstablished(None),
            settle: FieldPatch::Clear,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn apply(self, context: &mut AgentContext, definition: &AgentSpec) {
        let fallback_at = context.observed_at;
        self.apply_at(context, definition, context.observed_at, fallback_at);
    }

    pub(super) fn apply_at(
        mut self,
        context: &mut AgentContext,
        definition: &AgentSpec,
        observed_at: Timestamp,
        fallback_reading_at: Timestamp,
    ) {
        if self.markers_advance {
            if let FieldPatch::Set(error) = &self.turn_error
                && context
                    .turn_error
                    .as_ref()
                    .is_some_and(|stored| error.at <= stored.at)
            {
                self.turn_error = FieldPatch::Keep;
            }
            if let FieldPatch::Set(settle) = &self.settle
                && context
                    .settle
                    .as_ref()
                    .is_some_and(|stored| settle.at <= stored.at)
            {
                self.settle = FieldPatch::Keep;
            }
        }
        let prior_model_id = context.model_id.clone();
        let prior_model_display_name = context.model_display_name.clone();
        let prior_tokens = context.tokens.clone();

        self.session_name.apply(&mut context.session_name);
        self.session_preview.apply(&mut context.session_preview);
        self.model_id.apply(&mut context.model_id);
        self.model_display_name
            .apply(&mut context.model_display_name);
        self.effort.apply(&mut context.effort);
        self.fast.apply(&mut context.fast);
        self.model_context_limits
            .apply(&mut context.model_context_limits);

        let model_changed = prior_model_id != context.model_id
            || prior_model_display_name != context.model_display_name;
        self.tokens.apply(
            &mut context.tokens,
            prior_tokens.as_ref(),
            definition.kind,
            observed_at,
            fallback_reading_at,
            model_changed,
            definition.default_context_window,
            prior_model_id.as_deref(),
            context.model_id.as_deref(),
        );
        self.cost.apply(&mut context.cost);
        self.last_cache_write.apply(&mut context.last_cache_write);
        self.recorded_request_at
            .apply(&mut context.recorded_request_at);
        self.post_compaction_tokens
            .apply(&mut context.post_compaction_tokens);
        let prior_turn_error = context.turn_error.clone();
        let sets_turn_error = !self.turn_error.is_keep();
        self.turn_error.apply(&mut context.turn_error);
        if sets_turn_error && let Some(error) = &mut context.turn_error {
            error.stamp_model(prior_turn_error.as_ref(), context.model_id.as_deref());
        }
        self.settle.apply(&mut context.settle);
        self.permission_settle.apply(&mut context.permission_settle);
    }
}

impl LocalTokenPatch {
    #[cfg(test)]
    pub(super) fn as_value(&self) -> Option<&AgentTokenUsage> {
        match self {
            Self::PreserveEstablished(value) | Self::ReplaceCurrentPreservingSession(value) => {
                value.as_ref()
            }
            Self::Keep => None,
        }
    }

    #[cfg(test)]
    pub(super) fn into_value(self) -> Option<AgentTokenUsage> {
        match self {
            Self::PreserveEstablished(value) | Self::ReplaceCurrentPreservingSession(value) => {
                value
            }
            Self::Keep => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(
        self,
        target: &mut Option<AgentTokenUsage>,
        prior: Option<&AgentTokenUsage>,
        kind: &str,
        observed_at: Timestamp,
        fallback_reading_at: Timestamp,
        model_changed: bool,
        default_context_window: Option<u64>,
        prior_model_id: Option<&str>,
        final_model_id: Option<&str>,
    ) {
        match self {
            Self::Keep => (),
            Self::PreserveEstablished(mut incoming) => {
                let incoming_is_fresh_sentinel =
                    incoming.as_ref().is_some_and(inferred_fresh_tokens);
                let mut rejected = false;
                if let Some(tokens) = incoming.as_mut() {
                    rejected = merge_local_reading(
                        prior,
                        tokens,
                        kind,
                        observed_at,
                        fallback_reading_at,
                        false,
                    );
                }
                preserve_established_tokens(prior, &mut incoming, incoming_is_fresh_sentinel);
                if let Some(prior_fence) = prior.and_then(|tokens| tokens.reading_observed_at) {
                    match incoming.as_mut() {
                        None => {
                            incoming = Some(AgentTokenUsage {
                                reading_observed_at: Some(prior_fence),
                                ..AgentTokenUsage::default()
                            });
                        }
                        Some(tokens)
                            if !tokens.has_reading() && tokens.reading_observed_at.is_none() =>
                        {
                            tokens.reading_observed_at = Some(prior_fence);
                        }
                        Some(_) => {}
                    }
                }
                if !rejected
                    && !model_changed
                    && let Some(tokens) = incoming.as_mut()
                    && tokens.explicit_clear_at().is_some()
                    && tokens.context_window_size.is_none()
                {
                    tokens.context_window_size = prior.and_then(|prior| prior.context_window_size);
                }
                if !rejected {
                    preserve_cached_context_window(
                        prior,
                        default_context_window,
                        prior_model_id,
                        final_model_id,
                        incoming.as_mut(),
                    );
                }
                *target = incoming;
            }
            Self::ReplaceCurrentPreservingSession(mut incoming) => {
                if let Some(tokens) = incoming.as_mut() {
                    merge_local_reading(
                        prior,
                        tokens,
                        kind,
                        observed_at,
                        fallback_reading_at,
                        true,
                    );
                }
                replace_current_preserving_session(
                    prior,
                    &mut incoming,
                    model_changed,
                    observed_at,
                    fallback_reading_at,
                );
                *target = incoming;
            }
        }
    }
}

fn merge_local_reading(
    prior: Option<&AgentTokenUsage>,
    tokens: &mut AgentTokenUsage,
    kind: &str,
    observed_at: Timestamp,
    fallback_reading_at: Timestamp,
    clear_when_absent: bool,
) -> bool {
    let incoming_reading = reading::normalize_tokens_with_shim(
        kind,
        reading::ReadingChannel::Local,
        tokens,
        observed_at,
    );
    let explicit_clear = tokens.explicit_clear_at();
    let Some(prior_tokens) = prior else {
        if clear_when_absent && incoming_reading.is_none() && explicit_clear.is_none() {
            tokens.clear_reading_at(observed_at);
        }
        return false;
    };
    let update = match incoming_reading {
        Some(reading) => reading::ReadingUpdate::Replace(reading),
        None => {
            if let Some(clear_at) = explicit_clear {
                reading::ReadingUpdate::ClearAt(clear_at)
            } else if clear_when_absent {
                reading::ReadingUpdate::ClearAt(observed_at)
            } else {
                return false;
            }
        }
    };
    if prior_tokens.reading_rejected(update, fallback_reading_at) {
        tokens.copy_reading_from(prior_tokens);
        tokens.context_window_size = prior_tokens.context_window_size;
        return true;
    }
    if clear_when_absent && incoming_reading.is_none() && explicit_clear.is_none() {
        tokens.clear_reading_at(observed_at);
    }
    false
}

fn replace_current_preserving_session(
    prior: Option<&AgentTokenUsage>,
    incoming: &mut Option<AgentTokenUsage>,
    model_changed: bool,
    observed_at: Timestamp,
    fallback_reading_at: Timestamp,
) {
    let Some(prior) = prior else {
        return;
    };
    let Some(incoming) = incoming.as_mut() else {
        let mut preserved = prior.clone();
        let outcome = preserved.apply_reading_update_with_legacy(
            reading::ReadingUpdate::ClearAt(observed_at),
            fallback_reading_at,
            None,
        );
        if model_changed && outcome != reading::ReadingUpdateOutcome::Rejected {
            preserved.context_window_size = None;
        }
        *incoming = Some(preserved);
        return;
    };
    if !model_changed && incoming.context_window_size.is_none() {
        incoming.context_window_size = prior.context_window_size;
    }
    merge_session_usage(&mut incoming.session_usage, prior.session_usage.clone());
}

fn merge_session_usage(
    target: &mut Option<AgentSessionUsage>,
    incoming: Option<AgentSessionUsage>,
) {
    let Some(incoming) = incoming else {
        return;
    };
    let target = target.get_or_insert_with(AgentSessionUsage::default);
    target.input_tokens = monotonic_count(target.input_tokens, incoming.input_tokens);
    target.output_tokens = monotonic_count(target.output_tokens, incoming.output_tokens);
    target.cache_creation_input_tokens = monotonic_count(
        target.cache_creation_input_tokens,
        incoming.cache_creation_input_tokens,
    );
    target.cache_read_input_tokens = monotonic_count(
        target.cache_read_input_tokens,
        incoming.cache_read_input_tokens,
    );
    target.thinking_tokens = monotonic_count(target.thinking_tokens, incoming.thinking_tokens);
}

fn monotonic_count(prior: Option<u64>, incoming: Option<u64>) -> Option<u64> {
    match (prior, incoming) {
        (Some(prior), Some(incoming)) => Some(prior.max(incoming)),
        (prior, incoming) => prior.or(incoming),
    }
}

fn preserve_established_tokens(
    prior: Option<&AgentTokenUsage>,
    refresh: &mut Option<AgentTokenUsage>,
    incoming_is_fresh_sentinel: bool,
) {
    let Some(prior) =
        prior.filter(|tokens| established_token_usage(tokens) || tokens.session_usage.is_some())
    else {
        return;
    };
    let incoming_session = refresh
        .as_ref()
        .and_then(|tokens| tokens.session_usage.clone());
    match refresh {
        None => *refresh = Some(prior.clone()),
        Some(tokens) if incoming_is_fresh_sentinel => *tokens = prior.clone(),
        Some(tokens)
            if no_occupancy(tokens)
                && (established_token_usage(prior) || tokens.context_window_size.is_none()) =>
        {
            let incoming_window = tokens.context_window_size;
            *tokens = prior.clone();
            if tokens.context_window_size.is_none() {
                tokens.context_window_size = incoming_window;
            }
        }
        Some(_) => {}
    }
    if let Some(tokens) = refresh {
        merge_session_usage(&mut tokens.session_usage, incoming_session);
        merge_session_usage(&mut tokens.session_usage, prior.session_usage.clone());
    }
}

fn no_occupancy(tokens: &AgentTokenUsage) -> bool {
    !tokens.has_reading() && tokens.explicit_clear_at().is_none()
}

fn established_token_usage(tokens: &AgentTokenUsage) -> bool {
    tokens.reading().is_some_and(|reading| {
        reading.is_measured()
            && (reading.is_nonzero() || reading.call().is_some_and(|call| call.output() > 0))
    })
}

fn inferred_fresh_tokens(tokens: &AgentTokenUsage) -> bool {
    tokens.reading_shape.is_none()
        && tokens.used_percentage.is_none()
        && tokens.current_context_tokens.is_none()
        && tokens
            .current_usage
            .as_ref()
            .is_some_and(AgentCurrentUsage::is_zero)
}

fn preserve_cached_context_window(
    prior: Option<&AgentTokenUsage>,
    default_context_window: Option<u64>,
    prior_model_id: Option<&str>,
    final_model_id: Option<&str>,
    incoming: Option<&mut AgentTokenUsage>,
) {
    let (Some(prior), Some(default_context_window), Some(incoming)) =
        (prior, default_context_window, incoming)
    else {
        return;
    };
    let Some(prior_context_window) = prior.context_window_size else {
        return;
    };
    if incoming.context_window_size != Some(default_context_window)
        || prior_context_window == default_context_window
        || prior_model_id != final_model_id
    {
        return;
    }
    incoming.context_window_size = Some(prior_context_window);
}

/// Round and clamp a reported percentage to the `0..=100` gauge range.
pub(super) fn clamp_pct(value: Option<f64>) -> Option<u8> {
    value
        .filter(|value| value.is_finite())
        .map(|value| value.round().clamp(0.0, 100.0) as u8)
}

/// Resume state for exact, incremental pricing of one child's transcript.
/// A content-anchor mismatch restarts the fold; legacy cursors resume unverified.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentUsageCursor {
    /// Newest assistant request's token split, retained across incremental
    /// folds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_call: Option<super::AgentUsageSummary>,
    /// Provider transcript this cursor resumes. A path change resets the fold.
    pub transcript_path: String,
    /// Byte offset just past the last complete JSONL record consumed.
    pub offset: u64,
    /// CRC-32 of up to 4 KiB immediately before the nonzero byte offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<u32>,
    /// Newest non-synthetic `message.model` consumed from the child transcript,
    /// retained across incremental folds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Cumulative per-request-priced cost for every consumed child request.
    pub cost_usd: f64,
    /// At least one priceable request had no price, so the cumulative figure is
    /// incomplete and must not be displayed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unpriced: bool,
    /// Fingerprint of every price source used for this cursor. A changed
    /// fingerprint forces one full replay so both healed and changed rates
    /// apply to the cumulative figure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub book_fingerprint: Option<String>,
    /// Last keyed request, retained across statusline ticks so a contiguous
    /// duplicate can replace its earlier, less complete record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request: Option<PricedRequest>,
}

impl SubagentUsageCursor {
    /// Exact cumulative cost, hidden whenever any consumed request was unpriced.
    pub fn display_cost(&self) -> Option<f64> {
        (!self.unpriced).then_some(self.cost_usd)
    }
}

/// One request retained for the child-transcript duplicate replacement guard.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PricedRequest {
    /// `message.id`, a NUL separator, and `requestId`.
    pub key: String,
    pub cost_usd: f64,
    pub token_total: u64,
    /// Whether the request carried Claude's fast/priority pricing marker.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_speed: bool,
}

/// Per-subagent enrichment a paneless child cannot publish for itself. RimZ's
/// Claude mod reports each listed child's `type`, `model`, `effort`,
/// `description`, and `startTime`; RimZ also harvests the newest request's
/// token split from the child transcript so the expanded card paints what the
/// child is doing, what it has spent, and how long it has run. Identity-free
/// like [`AgentContext`] — the child it belongs to is the `(kind, agent_id)`
/// key it is filed under, never a field here. A provider without a child mod
/// feed simply has no record and the card degrades to its lifecycle row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentContext {
    /// Newest assistant request's four components from the child transcript,
    /// for window occupancy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<super::AgentUsageSummary>,
    /// The agent's type label (`Explore`, `review`, …) from the child entry's
    /// `type` field. Folds onto `AgentState.task` when the lifecycle events
    /// never provided one — the common case for fork agents that carry no
    /// `agent_type`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// Child-transcript model enrichment. Folds onto `AgentState.model` only
    /// when the lifecycle bracket never established one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort from the child report. Folds only while lifecycle
    /// metadata has not established the child's effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// What the parent asked this child to do (the Task tool's `description`).
    /// Painted after the child's type on the first row; absent before the first
    /// mod report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Exact cumulative per-request-priced child cost, when the provider exposes
    /// a dedicated transcript and every priceable request resolved. Display-only:
    /// parent/session spend already includes child requests, so this is never
    /// added to a group or provider total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// When the child began, from `startTime`. The card derives elapsed work as
    /// `(running ? now : last_activity) − started_at`. Absent when the upstream
    /// value is missing or unparseable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
    /// When the producer observed this record. Snapshot liveness comes from
    /// the rollup row; a sidecar without a surviving row is not joined.
    pub observed_at: Timestamp,
}

impl SubagentContext {
    pub fn with_cursor(&self, cursor: Option<&SubagentUsageCursor>) -> Self {
        let mut context = self.clone();
        context.cost_usd = cursor.and_then(SubagentUsageCursor::display_cost);
        context.usage = cursor.and_then(|cursor| cursor.last_call.clone());
        if let Some(model) = cursor.and_then(|cursor| cursor.model.clone()) {
            context.model = Some(model);
        }
        context
    }
}

/// One child's enrichment paired with the `agent_id` it belongs to — the
/// adapter's output for a single reported child, before the store stamps the
/// `kind` it is filed under. A mod report lists every child, so one observation
/// maps to one sidecar write keyed by `(kind, agent_id)`.
#[derive(Clone, Debug, PartialEq)]
pub struct SubagentObservation {
    pub agent_id: String,
    pub context: SubagentContext,
}

/// One report of a provider mod RimZ installs, as the adapter reads it: the
/// session it came from, the versions it checks in with, one observation per
/// child its agent list carries, and the session's own readings and markers.
#[derive(Clone, Debug, PartialEq)]
pub struct ModReport {
    pub session_id: String,
    pub mod_version: String,
    pub provider_version: Option<String>,
    pub subagents: Vec<SubagentObservation>,
    /// The session's sparse reading: context, rate windows, cost, version and a
    /// step's model and split from the mod; fast mode, any resting-turn marker
    /// and a model and split the mod lacks from the transcript it names.
    pub context: AgentContext,
    /// The report's usage carried a context window.
    pub readings: bool,
    /// A tool-call or turn-end report whose transcript the scan could read.
    pub turn_report: bool,
}

/// The provider account/plan a session authenticates against. The dashboard
/// reads account-level facts from the freshest session or the login probe,
/// never paints them per row. Delegated clients also carry each backing
/// credential's classification.
/// Source-agnostic: Codex fills it from the app-server `account/rateLimits/read`
/// plan type, Claude from `claude auth status` and a bound live profile answer.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentAccount {
    /// A short-lived classification awaiting the deciding session's provider.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
    /// Listed backing credentials, classified independently without nesting.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub credentials: std::collections::BTreeMap<String, AgentAccount>,
    /// Opaque usage owner for the selected backing credential, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    /// Opaque profile owner binding; never a display or diagnostic identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_fingerprint: Option<String>,
    /// Provider and variant identity used by account-usage caches. Kind-wide is
    /// omitted so snapshots written before this field remain byte-compatible.
    #[serde(default, skip_serializing_if = "ProviderAccountScope::is_kind_wide")]
    pub scope: ProviderAccountScope,
    /// Plan/subscription tier (`max`, `team`, `pro`), including adapter-normalized
    /// subtiers (`max_5x`, `max_20x`); display names stay separate from this identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Provider-supplied human plan name from an owner- and saved-plan-bound profile
    /// answer. Labels prefer it to the tier vocabulary; it never supplies a missing plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
    /// Provider-native account identifier when an integration exposes one.
    /// Display remains provider-specific; this stable value primarily keys
    /// account switches and machine-readable diagnostics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Whether the account is metered by rate-limit windows. `Some(false)` marks
    /// an unmetered (API-key) account, which the dashboard paints as an
    /// "infinite power" bar instead of a draining budget; `None` is unknown, and
    /// the dashboard infers metering from whether rate-limit windows are present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metered: Option<bool>,
    /// The agent binary's version: the newest of the out-of-band probe's reading
    /// and the `agent_version` live sessions reported, merged into the stored
    /// record. The panel header and the display-only provider capability badges
    /// read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The raw subscription-provider id the account runs on, for a
    /// multi-provider client (Pi's `auth.json` keys: `anthropic`, `openai`).
    /// Single-provider probes leave it `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    /// Credential-file mtime in Unix milliseconds, when the probe reads a
    /// file. The dashboard uses it as a login-recency signal; subprocess-only
    /// probes leave it unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials_updated_at_ms: Option<u64>,
    /// When a live session's source read these facts, in Unix milliseconds:
    /// the context writer stamps it when the account changes, so a later
    /// refresh that leaves the account alone does not make it look newer.
    /// The live merge into the login's record orders readings by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at_ms: Option<u64>,
}

impl AgentAccount {
    /// Whether this provisional account has no known backing credential.
    pub fn is_undecided(&self) -> bool {
        self.provisional && self.sub_provider.is_none()
    }

    /// Billing classification for provider prompt-cache defaults: metered
    /// accounts run on a subscription, unmetered accounts on an API key, and
    /// unknown metering yields `None`.
    pub(crate) fn sign_in(&self) -> Option<SignIn> {
        self.metered.map(|metered| {
            if metered {
                SignIn::Subscription
            } else {
                SignIn::ApiKey
            }
        })
    }
}

impl std::fmt::Debug for AgentAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentAccount")
            .field(
                "profile_fingerprint",
                &self.profile_fingerprint.as_ref().map(|_| "<redacted>"),
            )
            .field("scope", &self.scope)
            .field("provisional", &self.provisional)
            .field("credentials", &self.credentials)
            .field("account_key", &self.account_key)
            .field("plan", &self.plan)
            .field("plan_name", &self.plan_name)
            .field("account_id", &self.account_id)
            .field("metered", &self.metered)
            .field("version", &self.version)
            .field("sub_provider", &self.sub_provider)
            .field("credentials_updated_at_ms", &self.credentials_updated_at_ms)
            .field("read_at_ms", &self.read_at_ms)
            .finish()
    }
}

/// Temporal coverage for a cost total. Cumulative session totals are additive;
/// point-in-time current-usage prices stay display-only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostCoverage {
    /// A cumulative session total.
    #[default]
    Session,
    /// A price for replace-style current usage that cannot be added over time.
    CurrentUsage,
}

impl CostCoverage {
    pub(crate) const fn contributes_to_live_spend(self) -> bool {
        matches!(self, Self::Session)
    }

    fn is_session(&self) -> bool {
        matches!(self, Self::Session)
    }
}

/// A USD cost total plus the temporal coverage needed by additive spend policy.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentCost {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "CostCoverage::is_session")]
    pub coverage: CostCoverage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_api_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_lines_added: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_lines_removed: Option<u64>,
}

/// Token accounting from two deliberately separate scopes. `used_percentage`,
/// `current_context_tokens`, and `current_usage` describe the current context
/// window; `session_usage` carries cumulative lifetime counters when a provider
/// exposes those without exposing context occupancy. Only the current-window
/// fields drive gauges and compaction decisions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentTokenUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percentage: Option<u8>,
    /// Tokens currently occupying the context window, mirrored alongside
    /// `reading_shape` for legacy readers. How this field pairs with
    /// `current_usage` depends on `reading_shape` (`Call` decodes occupancy
    /// from `current_usage`, `ProviderAndCall` keeps both, and unmarked records
    /// pair the split only when its input sum equals this scalar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_context_tokens: Option<u64>,
    /// The most-recent API response's token composition, paired with occupancy
    /// according to `reading_shape` (`Call` and `ProviderAndCall` keep the
    /// split directly; unmarked records with a scalar pair it only when its
    /// input sum equals `current_context_tokens`). Absent before the first API
    /// call, and right after `/compact` on a provider that clears it there (agy
    /// keeps its pre-compaction reading until the next model call).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_usage: Option<AgentCurrentUsage>,
    /// Cumulative session-lifetime counters. These never establish context
    /// occupancy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_usage: Option<AgentSessionUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading_shape: Option<reading::ReadingShapeMarker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percentage_exact: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading_observed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub reading_is_estimate: bool,
}

impl AgentTokenUsage {
    pub(crate) fn from_reading(reading: reading::ContextReading) -> Self {
        let mut usage = Self::default();
        usage.write_reading(reading);
        usage
    }

    pub(in crate::agents) fn cleared(observed_at: Timestamp) -> Self {
        let mut usage = Self::default();
        usage.clear_reading_at(observed_at);
        usage
    }

    pub(in crate::agents) fn with_context_window(mut self, window: Option<u64>) -> Self {
        self.context_window_size = window;
        self
    }

    pub(in crate::agents) fn with_session_usage(
        mut self,
        session_usage: Option<AgentSessionUsage>,
    ) -> Self {
        self.session_usage = session_usage;
        self
    }

    pub(crate) fn decode_reading(
        &self,
        fallback_observed_at: Timestamp,
    ) -> reading::DecodedReading {
        use reading::{
            CallSplit, ContextReading, DecodedReading, Occupancy, OccupancyMeasure, ReadingBasis,
            decode_marked_reading, positive_window,
        };

        let observed_at = self.reading_observed_at.unwrap_or(fallback_observed_at);
        let basis = if self.reading_is_estimate {
            ReadingBasis::PostCompactionEstimate
        } else {
            ReadingBasis::Measured
        };
        let call = self
            .current_usage
            .as_ref()
            .and_then(CallSplit::from_current_usage);
        let pct = self
            .used_percentage_exact
            .and_then(Occupancy::percent)
            .or_else(|| self.used_percentage.map(Occupancy::percent_u8));
        let occ = self.current_context_tokens.map(Occupancy::tokens).or(pct);
        if let Some(marker) = self.reading_shape {
            return DecodedReading {
                reading: decode_marked_reading(
                    marker,
                    occ,
                    call,
                    self.used_percentage_exact,
                    basis,
                    observed_at,
                ),
                unpaired_call: None,
            };
        }
        let companion_percent = positive_window(self.context_window_size)
            .is_none()
            .then(|| pct.and_then(Occupancy::as_percent))
            .flatten();
        match (self.current_context_tokens, call, pct) {
            (Some(scalar), Some(call), _) => DecodedReading {
                reading: Some(
                    ContextReading::occupancy_only_with_basis(
                        Occupancy::tokens(scalar),
                        OccupancyMeasure::CallInput,
                        observed_at,
                        basis,
                    )
                    .with_optional_companion_percent(companion_percent),
                ),
                unpaired_call: Some(call),
            },
            (Some(scalar), None, _) => DecodedReading {
                reading: Some(
                    ContextReading::occupancy_only_with_basis(
                        Occupancy::tokens(scalar),
                        OccupancyMeasure::CallInput,
                        observed_at,
                        basis,
                    )
                    .with_optional_companion_percent(companion_percent),
                ),
                unpaired_call: None,
            },
            (None, Some(call), _) => DecodedReading {
                reading: Some(
                    ContextReading::from_call(call, observed_at)
                        .with_optional_companion_percent(companion_percent),
                ),
                unpaired_call: None,
            },
            (None, None, Some(pct)) => DecodedReading {
                reading: Some(ContextReading::occupancy_only_with_basis(
                    pct,
                    OccupancyMeasure::ProviderFigure,
                    observed_at,
                    basis,
                )),
                unpaired_call: None,
            },
            (None, None, None) => DecodedReading::default(),
        }
    }

    pub(crate) fn reading(&self) -> Option<reading::ContextReading> {
        self.decode_reading(self.reading_observed_at.unwrap_or(Timestamp::UNIX_EPOCH))
            .reading
    }

    fn clear_reading_payload(&mut self) {
        self.used_percentage = None;
        self.current_context_tokens = None;
        self.current_usage = None;
        self.reading_shape = None;
        self.used_percentage_exact = None;
        self.reading_is_estimate = false;
    }

    pub(in crate::agents) fn clear_reading(&mut self) {
        self.clear_reading_payload();
        self.reading_observed_at = None;
    }

    pub(in crate::agents) fn clear_reading_at(&mut self, observed_at: Timestamp) {
        self.clear_reading_payload();
        self.reading_observed_at = Some(observed_at);
    }

    pub(super) fn explicit_clear_at(&self) -> Option<Timestamp> {
        (self.reading_shape.is_none() && !self.has_reading_payload_fields())
            .then_some(self.reading_observed_at)
            .flatten()
    }

    #[cfg(test)]
    fn apply_reading_update(
        &mut self,
        update: reading::ReadingUpdate,
    ) -> reading::ReadingUpdateOutcome {
        let fallback = self.reading_observed_at.unwrap_or(Timestamp::UNIX_EPOCH);
        self.apply_reading_update_with_legacy(update, fallback, None)
    }

    fn reading_rejected(
        &self,
        update: reading::ReadingUpdate,
        fallback_observed_at: Timestamp,
    ) -> bool {
        let mut stored = self.decode_reading(fallback_observed_at).reading;
        let mut fence = self.reading_observed_at;
        update.apply(&mut stored, &mut fence) == reading::ReadingUpdateOutcome::Rejected
    }

    fn apply_reading_update_with_legacy(
        &mut self,
        update: reading::ReadingUpdate,
        fallback_observed_at: Timestamp,
        legacy_pct: Option<u8>,
    ) -> reading::ReadingUpdateOutcome {
        let mut current = self.decode_reading(fallback_observed_at).reading;
        let mut fence = self.reading_observed_at;
        let outcome = update.apply(&mut current, &mut fence);
        match outcome {
            reading::ReadingUpdateOutcome::Rejected => reading::ReadingUpdateOutcome::Rejected,
            reading::ReadingUpdateOutcome::Unchanged => match update {
                reading::ReadingUpdate::ClearAt(observed_at)
                    if current.is_none() && self.has_reading_payload_fields() =>
                {
                    self.clear_reading_at(observed_at);
                    reading::ReadingUpdateOutcome::Applied
                }
                reading::ReadingUpdate::Replace(reading) if self.reading_shape.is_none() => {
                    self.write_reading_with_legacy_percentage(reading, legacy_pct);
                    reading::ReadingUpdateOutcome::Applied
                }
                _ => reading::ReadingUpdateOutcome::Unchanged,
            },
            reading::ReadingUpdateOutcome::Applied => {
                match current {
                    Some(reading) => {
                        self.write_reading_with_legacy_percentage(reading, legacy_pct);
                    }
                    None => match fence {
                        Some(observed_at) => self.clear_reading_at(observed_at),
                        None => self.clear_reading(),
                    },
                }
                reading::ReadingUpdateOutcome::Applied
            }
        }
    }

    fn set_reading_observed_at(&mut self, observed_at: Timestamp) {
        if self.has_any_reading_field() {
            self.reading_observed_at = Some(observed_at);
        }
    }

    pub(super) fn has_reading(&self) -> bool {
        self.reading().is_some()
    }

    fn has_reading_payload_fields(&self) -> bool {
        self.reading_shape.is_some()
            || self.current_context_tokens.is_some()
            || self.current_usage.is_some()
            || self.used_percentage_exact.is_some()
            || self.used_percentage.is_some()
            || self.reading_is_estimate
    }

    pub(super) fn has_any_reading_field(&self) -> bool {
        self.has_reading_payload_fields() || self.reading_observed_at.is_some()
    }

    pub(in crate::agents) fn write_reading(&mut self, reading: reading::ContextReading) {
        self.clear_reading();
        self.reading_shape = Some(reading.shape_marker());
        self.reading_observed_at = Some(reading.observed_at());
        self.reading_is_estimate = reading.is_estimate();
        match reading.body() {
            reading::ReadingBody::Call(call) => {
                self.current_usage = Some(call.to_current_usage());
            }
            reading::ReadingBody::ProviderAndCall { occupancy, call } => {
                self.current_usage = Some(call.to_current_usage());
                self.write_occupancy_fields(occupancy);
            }
            reading::ReadingBody::OccupancyOnly { occupancy, .. } => {
                self.write_occupancy_fields(occupancy);
            }
        }
        if let Some(percent) = reading.companion_percent() {
            self.used_percentage_exact = Some(percent);
            self.used_percentage = Some(reading::round_percent(percent));
        }
    }

    pub(in crate::agents) fn write_reading_with_legacy_percentage(
        &mut self,
        reading: reading::ContextReading,
        legacy_pct: Option<u8>,
    ) {
        self.write_reading(reading);
        if self.used_percentage.is_none() {
            self.used_percentage = legacy_pct;
        }
    }

    fn write_occupancy_fields(&mut self, occupancy: reading::Occupancy) {
        if let Some(tokens) = occupancy.as_tokens() {
            self.current_context_tokens = Some(tokens);
        } else if let Some(percent) = occupancy.as_percent() {
            self.used_percentage_exact = Some(percent);
            self.used_percentage = occupancy.rounded_percent();
        }
    }

    pub(super) fn copy_reading_from(&mut self, source: &Self) {
        self.used_percentage = source.used_percentage;
        self.current_context_tokens = source.current_context_tokens;
        self.current_usage.clone_from(&source.current_usage);
        self.reading_shape = source.reading_shape;
        self.used_percentage_exact = source.used_percentage_exact;
        self.reading_observed_at = source.reading_observed_at;
        self.reading_is_estimate = source.reading_is_estimate;
    }
}

/// Cumulative token counters for one provider session. Cache creation is
/// billable input and thinking is generated output; cache reads remain a
/// separate figure and stay outside the headline total, matching the shared
/// `◇ ↘ ↗ ◌` token grammar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSessionUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_tokens: Option<u64>,
}

const CACHE_HIT_GOOD_MIN: u8 = 90;
const CACHE_HIT_CAUTION_MIN: u8 = 70;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheHealth {
    Good,
    Caution,
    Alarm,
}

impl CacheHealth {
    pub const fn classify(percent: u8) -> Self {
        if percent >= CACHE_HIT_GOOD_MIN {
            Self::Good
        } else if percent >= CACHE_HIT_CAUTION_MIN {
            Self::Caution
        } else {
            Self::Alarm
        }
    }
}

pub(crate) fn cache_hit_percent(cache_read: u64, fresh_or_written_input: u64) -> Option<u8> {
    let denominator = u128::from(cache_read) + u128::from(fresh_or_written_input);
    if denominator == 0 {
        return None;
    }
    let rounded = (u128::from(cache_read) * 100 + denominator / 2) / denominator;
    Some(rounded.min(100) as u8)
}

impl AgentSessionUsage {
    pub(crate) fn displayed_input_tokens(&self) -> u64 {
        self.input_tokens
            .unwrap_or(0)
            .saturating_add(self.cache_creation_input_tokens.unwrap_or(0))
    }

    pub(crate) fn displayed_output_tokens(&self) -> u64 {
        self.output_tokens
            .unwrap_or(0)
            .saturating_add(self.thinking_tokens.unwrap_or(0))
    }

    pub(crate) fn displayed_total_tokens(&self) -> u64 {
        self.displayed_input_tokens()
            .saturating_add(self.displayed_output_tokens())
    }

    pub(crate) fn cache_read_tokens(&self) -> u64 {
        self.cache_read_input_tokens.unwrap_or(0)
    }

    pub(crate) fn cache_hit_percent(&self) -> Option<u8> {
        cache_hit_percent(self.cache_read_tokens(), self.displayed_input_tokens())
    }

    pub(crate) fn is_zero(&self) -> bool {
        self.displayed_total_tokens() == 0 && self.cache_read_tokens() == 0
    }
}

/// The token breakdown of the most-recent API response. Cache reads dominate a
/// long session; cache writes spike on fresh file reads; `input_tokens` is the
/// live, uncached turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentCurrentUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
}

impl AgentCurrentUsage {
    /// Whether the breakdown carries no token count at all: every field is
    /// either absent or explicitly zero.
    pub(super) fn is_zero(&self) -> bool {
        [
            self.input_tokens,
            self.output_tokens,
            self.cache_creation_input_tokens,
            self.cache_read_input_tokens,
        ]
        .into_iter()
        .all(|count| count.unwrap_or(0) == 0)
    }
}

/// The rate-limit windows the agent surfaces. Temporal windows carry their own length for labels
/// and refill projection. Scoped windows retain provider identity: durationless named quotas stand
/// alone, while model sub-caps carry their parent's duration without becoming account-wide temporal
/// limits.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRateLimits {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<RateLimitWindow>,
}

impl AgentRateLimits {
    /// Fill missing observation times without replacing existing stamps.
    /// Statusline persistence carries the stamp of unchanged best-effort
    /// content; account usage probes stamp their windows before requesting them.
    pub(crate) fn stamped_at(mut self, observed_at: Timestamp) -> Self {
        for window in &mut self.windows {
            window.observed_at.get_or_insert(observed_at);
        }
        self
    }

    /// Whether this reading's content predates its shortest temporal window's
    /// reset, so the whole payload is stale even where a longer window remains
    /// current. A payload with no dated temporal window falls back to its
    /// earliest dated named quota. This reading-level gate complements the
    /// per-window content stamps: a longer window can remain unchanged across
    /// the shortest window's reset. A reading with no dated window remains
    /// fresh as a last-resort backstop.
    pub(crate) fn content_stale_at(&self, now: Timestamp) -> bool {
        let duration_reset = self
            .windows
            .iter()
            .filter_map(|window| Some((window.duration_mins?, window.resets_at?)))
            .min_by_key(|(mins, _)| *mins)
            .map(|(_, resets_at)| resets_at);
        duration_reset
            .or_else(|| {
                self.windows
                    .iter()
                    .filter(|window| window.scope.is_some())
                    .filter_map(|window| window.resets_at)
                    .min()
            })
            .is_some_and(|resets_at| resets_at <= now)
    }
}

/// Provider-defined identity and compact presentation label for a named quota or model sub-cap
/// (`model:<name>`). The stable `id` participates in fusion and cache identity; `label` is clipped
/// by the renderer to its fixed three-cell window-label slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimitWindowScope {
    pub id: String,
    pub label: String,
}

/// Stable provider-agnostic identity for one rate-limit lane. Existing temporal
/// windows retain duration identity; named provider quotas use their scope id.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RateLimitWindowKey {
    Duration(Option<u32>),
    Scope(String),
}

/// Integer usage in the provider's units, shared across an account's unscoped windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowAmount {
    pub used: u64,
    #[serde(deserialize_with = "deserialize_window_limit")]
    pub limit: u64,
}

impl WindowAmount {
    /// Floor the used share; only reaching the cap exhausts the window.
    pub(crate) fn used_percentage(self) -> u8 {
        if self.used >= self.limit {
            return 100;
        }
        (u128::from(self.used) * 100 / u128::from(self.limit)) as u8
    }
}

fn deserialize_window_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u64, D::Error> {
    std::num::NonZeroU64::deserialize(deserializer).map(std::num::NonZeroU64::get)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RateLimitWindow {
    /// Optional provider-defined identity for named quotas and model sub-caps. A scope id is
    /// stable across readings; its label is display-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RateLimitWindowScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percentage: Option<u8>,
    /// Known integer usage and cap, absent when the usage reading is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<WindowAmount>,
    /// Reset instant, parsed to a typed timestamp on ingest so renderers format
    /// a countdown rather than re-parsing a raw value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<Timestamp>,
    /// The temporal window's length in minutes — its identity when `scope` is
    /// absent, the source of its bar label, and the roll-forward length once it
    /// refills while idle. Named quotas leave it absent; model sub-caps carry their parent's
    /// duration and fold onto its bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<u32>,
    /// Content provenance for fusion. For a [`WindowSource::BestEffort`]
    /// statusline, when this window's unchanged content was first captured,
    /// a lower bound on when it was last true. A sidecar's first windows use
    /// the earlier of capture and the verified owner process's start, so an
    /// in-process session switch cannot freshen replayed content. An unknown
    /// owner falls back to capture. Replayed content keeps its prior stamp;
    /// new windows in an already populated sidecar take capture time.
    /// For a [`WindowSource::Authoritative`] window, a time taken before the
    /// request that read it: an account usage probe's first attempt, or the
    /// app-server read for a session sidecar. Reconfirming an unchanged value
    /// is fresh information.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<Timestamp>,
    /// Where the reading came from, deciding how far the fusion trusts a drop.
    #[serde(default, skip_serializing_if = "WindowSource::is_best_effort")]
    pub source: WindowSource,
    /// The provider is not enforcing this duration, inferred from an omission
    /// in an authoritative reading or a response shape without this window.
    /// The next reading that reports the duration replaces this marker.
    #[serde(default, skip_serializing_if = "is_false")]
    pub lifted: bool,
    /// The clock runs on a fixed schedule whether or not anything is used, as
    /// a billing month does, so the window is never
    /// [`not_started`](Self::not_started). `duration_mins` stays its identity
    /// and nominal length even when the period runs longer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fixed_period: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Where a [`RateLimitWindow`] reading came from, deciding how far the fusion
/// trusts it. A current official-API reading anchors the window in either
/// direction; only a later best-effort reading may overlay it, with a refill
/// requiring confirmation unless the reset timer advances.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowSource {
    /// Queried from the provider's official usage API (Claude OAuth usage,
    /// Codex app-server `account/rateLimits/read`). Truth at its `observed_at`:
    /// it overrides readings observed no later than itself, climb or drop.
    Authoritative,
    /// Derived from the agent's statusline payload. Current while the agent
    /// works, but an idle session re-emits a stale payload, so a downward move
    /// requires a reset-timer advance or a confirmed near-full refill.
    #[default]
    BestEffort,
}

impl WindowSource {
    /// Whether this is the default ([`WindowSource::BestEffort`]) — lets serde
    /// omit the common case and a cold cache deserialize to the safe reading.
    pub(super) fn is_best_effort(&self) -> bool {
        matches!(self, WindowSource::BestEffort)
    }

    /// Whether this reading came from an official-API query.
    pub(crate) fn is_authoritative(&self) -> bool {
        matches!(self, WindowSource::Authoritative)
    }
}

/// Grace allowed when judging a not-started window: a reset still within this
/// much of a full window-length out counts as "clock not begun", absorbing the
/// small skew between the first token and the provider stamping the reset.
const NOT_STARTED_GRACE: SignedDuration = SignedDuration::from_secs(120);

/// Usage at or below this percentage still represents a fresh provider window.
const FRESH_WINDOW_USAGE_FLOOR: u8 = 1;

/// Treat the first five percent of a budget window as already elapsed for pace
/// math. This damps early-window tones and marks the
/// cutoff below which renderers show no pace number.
const PACE_ELAPSED_FLOOR: f64 = 0.05;

/// Used share divided by elapsed share, damped during a fresh window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaceReading {
    pub ratio: f64,
    pub elapsed_share: f64,
}

impl PaceReading {
    /// Whether the elapsed share is at or past the early-window damping floor.
    pub fn past_floor(self) -> bool {
        self.elapsed_share >= PACE_ELAPSED_FLOOR
    }
}

impl RateLimitWindow {
    /// Burn-rate pace for a budget window: used share divided by elapsed share.
    /// `1.0` means the current spend rate exactly lasts to reset. The first slice
    /// of a fresh window is floored so a tiny amount of usage does not explode the
    /// ratio, while the returned elapsed share remains raw for signal gating.
    /// Overdue reset times clamp to a full elapsed window. A reset at or beyond
    /// the window's length means a sliding clock has not begun, so there is no
    /// pace; a fixed period there is in its first slice and reads zero elapsed.
    pub fn pace(&self, now: Timestamp) -> Option<PaceReading> {
        let used_percentage = self.used_percentage?;
        let duration = SignedDuration::from_secs(i64::from(self.duration_mins?) * 60);
        let until_reset = self.resets_at?.duration_since(now);
        let duration_secs = duration.as_secs();
        if duration_secs <= 0 {
            return None;
        }
        let elapsed_secs = duration_secs - until_reset.as_secs();
        if elapsed_secs <= 0 && !self.fixed_period {
            return None;
        }
        let elapsed_share = (elapsed_secs as f64 / duration_secs as f64).clamp(0.0, 1.0);
        let ratio = (f64::from(used_percentage) / 100.0) / elapsed_share.max(PACE_ELAPSED_FLOOR);
        Some(PaceReading {
            ratio,
            elapsed_share,
        })
    }

    pub(crate) fn key(&self) -> RateLimitWindowKey {
        self.scope.as_ref().map_or_else(
            || RateLimitWindowKey::Duration(self.duration_mins),
            |scope| RateLimitWindowKey::Scope(scope.id.clone()),
        )
    }

    /// Whether this scoped window partitions the unscoped parent's allowance.
    pub(crate) fn sub_cap_of(&self, parent: &Self) -> bool {
        self.scope.is_some()
            && parent.scope.is_none()
            && self.duration_mins.is_some()
            && self.duration_mins == parent.duration_mins
    }

    /// Project dated unscoped windows to `now`, refilling and rolling their reset forward. Scoped
    /// readings retain provider truth so status consumers can distinguish spent and elapsed quotas;
    /// display consumers clear expired scoped usage separately.
    pub(crate) fn projected_at(self, now: Timestamp) -> Self {
        match (self.resets_at, self.duration_mins) {
            (Some(resets_at), Some(mins)) if self.scope.is_none() && resets_at <= now => {
                let resets_at = self.rolled_reset(resets_at, mins, now);
                Self {
                    scope: self.scope,
                    used_percentage: Some(0),
                    amount: self.amount.map(|amount| WindowAmount { used: 0, ..amount }),
                    resets_at,
                    duration_mins: Some(mins),
                    observed_at: self.observed_at,
                    source: self.source,
                    lifted: self.lifted,
                    fixed_period: self.fixed_period,
                }
            }
            _ => self,
        }
    }

    /// The next reset of a window whose reset at `resets_at` has passed. A fixed
    /// period begins each period at the last one's reset, so it steps from
    /// `resets_at` by whole periods; a sliding clock restarts from `now`.
    fn rolled_reset(&self, resets_at: Timestamp, mins: u32, now: Timestamp) -> Option<Timestamp> {
        let period = SignedDuration::from_secs(i64::from(mins) * 60);
        let periods_passed = now
            .duration_since(resets_at)
            .as_secs()
            .checked_div(period.as_secs());
        let start = match periods_passed {
            Some(periods) if self.fixed_period => resets_at
                .checked_add(SignedDuration::from_secs(periods * period.as_secs()))
                .ok()?,
            _ => now,
        };
        start.checked_add(period).ok()
    }

    /// Whether this window's budget is spent — the provider reports the cap as
    /// `used_percentage == 100` once the window is exhausted. Display code
    /// combines this with a per-agent pause certificate or a stalled running
    /// turn; the spent window alone does not change an agent's row.
    pub fn is_spent(&self) -> bool {
        self.used_percentage.is_some_and(|pct| pct >= 100)
    }

    /// Whether this spent duration window still has a future natural reset.
    /// Missing and elapsed reset clocks cannot drive redemption or attention
    /// policy.
    pub(super) fn spent_with_future_reset(&self, now: Timestamp) -> bool {
        self.scope.is_none()
            && self.duration_mins.is_some_and(|mins| mins > 0)
            && self.is_spent()
            && self.resets_at.is_some_and(|reset| reset > now)
    }

    /// Whether this window's sliding clock has not begun. These budgets start on
    /// the first billable token, so until then the provider keeps `resets_at`
    /// slid ~a full window-length ahead of the reading's `observed_at` (or of
    /// `now` when the window is unstamped). Once `resets_at <= now`, the reset
    /// has passed and this returns `false`. Detection keys on that reset
    /// distance, not a 0% reading — a fresh 5h window still reports ~1% used,
    /// never 0 — so any usage above the ~1% floor short-circuits to "started"
    /// regardless of the reset (this also covers a spent window at 100%). An
    /// absent reset or duration can't be judged this way, so it reads as
    /// started: a known reading whose countdown is a real one. A
    /// [`fixed_period`](Self::fixed_period) window, such as a billing month,
    /// runs whatever the usage and always reads as started. Drives the
    /// dashboard's no-countdown "ready to start" treatment.
    pub fn not_started(&self, now: Timestamp) -> bool {
        if self.fixed_period || self.used_percentage > Some(FRESH_WINDOW_USAGE_FLOOR) {
            return false;
        }
        let (Some(reset), Some(mins)) = (self.resets_at, self.duration_mins) else {
            return false;
        };
        if reset <= now {
            return false;
        }
        let full = SignedDuration::from_secs(i64::from(mins) * 60);
        let reference = self.observed_at.unwrap_or(now);
        reset.duration_since(reference) >= full - NOT_STARTED_GRACE
    }

    /// Whether a known-usage window's clock has not begun: either
    /// [`not_started`](Self::not_started) or an unscoped reset-less unspent
    /// placeholder (a known duration with no reset and usage below 100%).
    /// `lifted` is the caller's to check first.
    pub fn clock_not_begun(&self, now: Timestamp) -> bool {
        self.used_percentage.is_some()
            && (self.not_started(now)
                || (self.scope.is_none()
                    && self.resets_at.is_none()
                    && self.duration_mins.is_some()
                    && !self.is_spent()))
    }

    /// The budget left in this window as every surface displays it, in
    /// percent; `None` when usage is unknown. A window whose clock has not
    /// begun reads full: one that satisfies
    /// [`clock_not_begun`](Self::clock_not_begun), including Codex's
    /// placeholder before the first token (an unscoped window that reports
    /// ≈99% used with a known duration and no reset). A scoped window of that
    /// shape is a sub-cap and reads its own remainder. `lifted` is the caller's
    /// to check first.
    pub fn remaining_percentage(&self, now: Timestamp) -> Option<u8> {
        let raw = 100u8.saturating_sub(self.used_percentage?);
        Some(if self.clock_not_begun(now) { 100 } else { raw })
    }
}

/// What kind of provider API error ended a turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnErrorClass {
    /// The turn stopped on a spent rate-limit window. It projects and
    /// auto-continues from the fused account budget: a recovering subscription
    /// window parks the row until its reset deadline, independent of one
    /// paused session's frozen context reading.
    PausedRateLimit,
    /// The turn stopped on a paid extra-credit/spend cap. It remains resumable
    /// when the fused account budget still has a recovering subscription mana
    /// bar; disabled or exhausted extra credits do not make that park terminal.
    PausedSpendLimit,
    /// The provider was overloaded or returned a transient server error. There
    /// is no local reset window to wait for, so the row stays paused until a
    /// newer hook event self-clears it.
    PausedOverloaded,
    /// The turn ended without machine-readable cause. It renders like a failed
    /// turn and never arms automatic resume until another evidence channel
    /// proves a resumable class.
    Unknown,
    /// The provider refuses this login's subscription access.
    NotEntitled,
    /// Any other provider API error: actionable failure with the upstream text
    /// on the card.
    #[default]
    Failed,
}

/// Cap on provider error text surfaced on the agent card. Upstream messages are
/// one short line; the cap only guards a pathological entry.
const TURN_ERROR_LABEL_MAX: usize = 200;

/// The provider error text an agent card shows: trimmed, `None` when blank,
/// else its first [`TURN_ERROR_LABEL_MAX`] chars.
pub(in crate::agents) fn cap_turn_error_label(text: &str) -> Option<String> {
    let text = super::payload::non_empty_trimmed(text)?;
    Some(text.chars().take(TURN_ERROR_LABEL_MAX).collect())
}

impl TurnErrorClass {
    /// Whether provider capacity paused the turn instead of failing it.
    pub(crate) fn pauses_turn(self) -> bool {
        matches!(
            self,
            Self::PausedRateLimit | Self::PausedSpendLimit | Self::PausedOverloaded
        )
    }

    /// The class in words, for a surface whose marker carries no provider label.
    pub(crate) fn words(self) -> &'static str {
        match self {
            Self::PausedRateLimit => "rate limit",
            Self::PausedSpendLimit => "spend limit",
            Self::PausedOverloaded => "provider overloaded",
            Self::Unknown => "unknown error",
            Self::Failed => "provider error",
            Self::NotEntitled => "plan lapsed",
        }
    }

    /// Whether the pause follows a resumable rate or spend window.
    pub fn is_limit(self) -> bool {
        matches!(self, Self::PausedRateLimit | Self::PausedSpendLimit)
    }

    /// The class of a provider error: the adapter's `verdict` when its provider gives a
    /// structured one, else the shared text rule over the error `label`. An adapter passes its
    /// verdict here and never edits or discards the text rule's answer.
    pub(in crate::agents) fn of_provider_error(verdict: Option<Self>, label: Option<&str>) -> Self {
        verdict.unwrap_or_else(|| Self::classify_label(label))
    }

    /// Classify a capped upstream provider-error label into the display and
    /// auto-resume bucket shared by every adapter.
    pub(super) fn classify_label(label: Option<&str>) -> Self {
        let Some(label) = label else {
            return Self::Failed;
        };
        let lower = label.to_ascii_lowercase();
        if is_usage_cap_error(&lower) {
            return Self::Failed;
        }
        let status = http_error_status(&lower);
        if names_spend_limit(label) {
            Self::PausedSpendLimit
        } else if lower.contains("usage limit")
            || lower.contains("session limit")
            || lower.contains("rate limit")
            || lower.contains("quota")
            || lower.contains("too many requests")
            || status == Some(429)
        {
            Self::PausedRateLimit
        } else if is_transient_server_error(&lower)
            || status.is_some_and(|code| (500..600).contains(&code))
        {
            Self::PausedOverloaded
        } else {
            Self::Failed
        }
    }
}

/// Whether a provider error label names a spend limit, the paused class's own wording: the
/// Anthropic API's usage cap ([`is_usage_cap_error`]) is none, even when it says "spend limit".
pub(in crate::agents) fn names_spend_limit(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    lower.contains("spend limit") && !is_usage_cap_error(&lower)
}

/// Whether the text is the Anthropic API's spend cap, which no window refills:
/// Claude Code's `usage_cap_reached` matcher,
/// `/reached your specified[\w\s-]*?usage limits/`, over the lowercased text.
fn is_usage_cap_error(lower: &str) -> bool {
    lower.split("reached your specified").skip(1).any(|suffix| {
        suffix
            .split_once("usage limits")
            .is_some_and(|(middle, _)| {
                middle.chars().all(|ch| {
                    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') || ch.is_whitespace()
                })
            })
    })
}

/// The HTTP status a provider error text reports. The status must immediately
/// follow a marker so an unrelated URL, source line, or token count cannot cast
/// a verdict.
fn http_error_status(lower: &str) -> Option<u16> {
    const MARKERS: [&str; 3] = ["status", "gateway", "error code"];
    for marker in MARKERS {
        for (offset, _) in lower.match_indices(marker) {
            if lower[..offset]
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric())
            {
                continue;
            }
            let suffix = &lower[offset + marker.len()..];
            let digits = suffix.trim_start_matches(|ch: char| {
                ch.is_ascii_whitespace() || matches!(ch, ':' | '/' | '=')
            });
            if digits.len() == suffix.len() {
                continue;
            }
            let bytes = digits.as_bytes();
            if bytes.len() < 3
                || !bytes[..3].iter().all(u8::is_ascii_digit)
                || bytes.get(3).is_some_and(u8::is_ascii_digit)
            {
                continue;
            }
            let code = u16::from(bytes[0] - b'0') * 100
                + u16::from(bytes[1] - b'0') * 10
                + u16::from(bytes[2] - b'0');
            if (400..600).contains(&code) {
                return Some(code);
            }
        }
    }
    None
}

fn is_transient_server_error(lower: &str) -> bool {
    lower.contains("overloaded")
        || lower.contains("at capacity")
        || lower.contains("high demand")
        || lower.contains("server is busy")
        || lower.contains("internal server error")
        || lower.contains("server error")
        || lower.contains("service unavailable")
        || lower.contains("bad gateway")
        || lower.contains("gateway timeout")
        || lower.contains("no response from api")
        || lower.contains("stalled")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection error")
        || lower.contains("connection closed")
        || lower.contains("connection reset")
        || lower.contains("connection lost")
        || lower.contains("socket hang up")
        || lower.contains("broken pipe")
        || lower.contains("econnreset")
        || lower.contains("mid-response")
        || lower.contains("mid-stream")
        || lower.contains("network error")
}

/// A provider API error from a hook payload or local transcript/rollout tail.
/// The projection compares [`at`](Self::at) against the row's `last_activity`
/// for live `running` rows and against `turn_started_at` for terminal `failed`
/// rows, so stale markers from prior turns do not reclassify fresh work. An
/// [`ended_turn`](Self::ended_turn) marker newer than `last_activity` also
/// releases a `waiting` row's blocking asks and displays the turn's outcome.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentTurnError {
    /// Whether this record proves the turn ended, rather than a mid-turn error.
    /// Older sidecars and unproven provider records leave it false. Codex also
    /// writes false markers in the middle of a turn, from its rollout
    /// `turn_error`, `stream_error`, and `error` records, so a false marker
    /// does not prove the turn is over.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ended_turn: bool,
    /// The display class for the dead turn. Older sidecars omitted this field;
    /// deserialize them as [`TurnErrorClass::Failed`] so stale markers remain
    /// conservative.
    #[serde(default)]
    pub class: TurnErrorClass,
    /// The transcript wall-clock timestamp of the dead turn's error entry — the
    /// guard the projection compares against `last_activity`. A clock skew
    /// fails safe: a suppressed real death still hits the stall window, and a
    /// stale error can never escalate a row whose activity has moved past it.
    pub at: Timestamp,
    /// The upstream error text ("API Error: Overloaded"), length-capped by the
    /// detector. Provider-generated, not user content, but content-ish all the
    /// same — gate it under a payload-mode content loader when one lands, never
    /// the timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The context's model id when this marker first landed: the model the
    /// provider refused. A later write of the same marker (a statusline push
    /// after `/model` re-derives it with the new model id) keeps the first stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// When the limit the stop names refills: the marker's [`at`](Self::at) plus the refill
    /// span the provider's own stop report states, on the same clock. Absent when the stop
    /// names no refill that parses, or the sum overflows; only Antigravity's stop decode
    /// fills it. A marker that names a refill never confirms a model refusal
    /// (`ProviderCapacity::confirms_refusal`). While the marker is displayed, its refill joins
    /// the spent windows' resets in [`super::AgentState::limit_refill`], the refill
    /// auto-continue arms at, a launched child's limit hold reads, and a workflow's limited
    /// agent reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refill_at: Option<Timestamp>,
}

impl AgentTurnError {
    /// Whether `text` is this marker's own error text, as a provider that sends its error as
    /// the turn's final message gives it.
    pub(crate) fn is_own_text(&self, text: &str) -> bool {
        self.label.is_some() && self.label == cap_turn_error_label(text)
    }

    /// The marker every adapter builds for a provider error seen `at`, before it sets
    /// [`ended_turn`](Self::ended_turn): classed by [`TurnErrorClass::of_provider_error`].
    pub(in crate::agents) fn classified(
        at: Timestamp,
        label: Option<String>,
        verdict: Option<TurnErrorClass>,
    ) -> Self {
        Self {
            ended_turn: false,
            class: TurnErrorClass::of_provider_error(verdict, label.as_deref()),
            at,
            label,
            model: None,
            refill_at: None,
        }
    }

    /// Stamp an incoming marker with its model: keep the stored marker's stamp
    /// when it is the same marker or an older one of the same class (`at` no
    /// later than `prior`'s) and already carries a model, else `model_id`, the
    /// context's model id at this write.
    pub(crate) fn stamp_model(&mut self, prior: Option<&Self>, model_id: Option<&str>) {
        self.model = match prior {
            Some(prior) if prior.at >= self.at && prior.class == self.class => {
                prior.model.clone().or_else(|| model_id.map(str::to_owned))
            }
            _ => model_id.map(str::to_owned),
        };
    }
}

/// The pull request the agent associates with the session, when it reports one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentPullRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_state: Option<String>,
}

#[cfg(test)]
mod tests;
