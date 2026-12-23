use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::ids::{AgentSessionId, MessageId};

use super::LocalContextRefresh;
use super::definition::AgentSpec;

pub mod reading;
pub mod record;
mod token_usage;

pub use token_usage::AgentTokenUsage;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResolvedContextLimits {
    pub(crate) default_window: Option<u64>,
    pub(crate) window: Option<u64>,
    pub(crate) compaction: Option<super::registry::NativeCompaction>,
}

impl ResolvedContextLimits {
    pub(crate) fn default_window(kind: &str) -> Option<u64> {
        super::registry::spec_by_kind(kind).and_then(|spec| spec.default_context_window)
    }

    pub(crate) fn for_kind(
        kind: &str,
        observed_window: Option<u64>,
        auto_compact: Option<u64>,
        context_capacity: Option<u64>,
        context: Option<&AgentContext>,
    ) -> Self {
        let default_window = Self::default_window(kind);
        let window = observed_window
            .filter(|window| *window > 0)
            .or(default_window)
            .filter(|window| *window > 0);
        let compaction = window.and_then(|window| {
            let limits = context.and_then(|context| {
                context
                    .model_context_limits
                    .as_ref()
                    .filter(|limits| context.model_id.as_deref() == Some(limits.model.as_str()))
            });
            super::registry::native_compaction(kind, auto_compact, window, context_capacity, limits)
        });
        Self {
            default_window,
            window,
            compaction,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestRetry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
}

impl RequestRetry {
    pub(crate) fn label(self) -> String {
        let attempt = self.attempt.filter(|n| *n > 0);
        let wait = self.wait_ms.filter(|ms| *ms > 0).map(|ms| {
            if ms < 1_000 {
                format!("{ms}ms")
            } else {
                crate::utils::time::format_duration_compact(std::time::Duration::from_secs(
                    ms.div_ceil(1_000),
                ))
            }
        });
        match (attempt, wait) {
            (Some(attempt), Some(wait)) => format!("retrying #{attempt} in {wait}"),
            (Some(attempt), None) => format!("retrying #{attempt}"),
            (None, Some(wait)) => format!("retrying in {wait}"),
            (None, None) => "retrying".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LivePermissionMode {
    Plan,
    Ask,
    AcceptEdits,
    Auto,
    Yolo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheWriteRetention {
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "unsplit")]
    Unsplit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignIn {
    Subscription,
    ApiKey,
}

impl SignIn {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Subscription => "subscription",
            Self::ApiKey => "api-key",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptCacheLifetime {
    Off,
    Infinite,
    For(std::time::Duration),
}

impl PromptCacheLifetime {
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

#[derive(Clone, Debug, PartialEq)]
pub struct ContextObservation {
    pub agent_id: AgentSessionId,
    pub context: AgentContext,
    pub provider_at_rest: bool,
    pub provider_permission_pending: Option<bool>,
    pub turn_error_observed: bool,
    pub request_retry_observed: bool,
    pub permission_mode_observed: bool,
    pub session_name_observed: bool,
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
            request_retry_observed: false,
            permission_mode_observed: false,
            session_name_observed: false,
        })
    }
}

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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentContext {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<LivePermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_retry: Option<RequestRetry>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_request_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unstopped_rest_at: Option<Timestamp>,
    #[serde(
        default,
        alias = "post_compaction_tokens",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_post_compaction_estimate"
    )]
    pub post_compaction_estimate: Option<AgentTokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<AgentTokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context_limits: Option<ModelContextLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limits: Option<AgentRateLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<AgentPullRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AgentAccount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_opened_by: Vec<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error: Option<AgentTurnError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle: Option<TurnSettle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_settle: Option<PermissionSettle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_observed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_released_at: Option<Timestamp>,
    pub observed_at: Timestamp,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnSettleOutcome {
    Complete,
    PlanProposed,
    NativeWait,
    Interrupted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSettle {
    pub at: Timestamp,
    pub outcome: TurnSettleOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSettle {
    pub ask_since: Timestamp,
    pub at: Timestamp,
}

impl PermissionSettle {
    pub(super) fn answers(self, since: Timestamp) -> bool {
        self.ask_since == since && self.at > since
    }
}

impl TurnSettle {
    pub fn new(at: Timestamp, outcome: TurnSettleOutcome) -> Self {
        Self { at, outcome }
    }
}

fn deserialize_post_compaction_estimate<'de, D>(
    deserializer: D,
) -> Result<Option<AgentTokenUsage>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Wire {
        Usage(Box<AgentTokenUsage>),
        LegacyTokens(u64),
    }

    Ok(
        Option::<Wire>::deserialize(deserializer)?.map(|wire| match wire {
            Wire::Usage(usage) => *usage,
            Wire::LegacyTokens(tokens) => {
                AgentTokenUsage::from_legacy_post_compaction_tokens(tokens)
            }
        }),
    )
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
            permission_mode: None,
            request_retry: None,
            thinking_enabled: None,
            output_style: None,
            vim_mode: None,
            agent_version: None,
            exceeds_200k_tokens: None,
            cost: None,
            last_cache_write: None,
            recorded_request_at: None,
            unstopped_rest_at: None,
            post_compaction_estimate: None,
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

    pub(super) fn latest_unstopped_rest(&self) -> Option<Timestamp> {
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

    pub(crate) fn has_waiting_settle(&self) -> bool {
        self.settle.is_some_and(|settle| {
            matches!(
                settle.outcome,
                TurnSettleOutcome::NativeWait | TurnSettleOutcome::PlanProposed
            )
        })
    }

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
        self.post_compaction_estimate
            .as_ref()
            .and_then(|usage| usage.decode_reading(self.observed_at).reading)
            .filter(|reading| reading.is_estimate())
    }

    pub(super) fn retire_readings(
        &mut self,
        retired: reading::RetiredReadings,
        compacted_unmeasured: bool,
        compacted_at: Option<Timestamp>,
    ) {
        if let Some(tokens) = self.tokens.as_mut() {
            tokens.retire_for_display(self.observed_at, retired, compacted_unmeasured);
        }
        if self
            .post_compaction_estimate_reading()
            .is_some_and(|reading| {
                compacted_at.is_some_and(|at| reading.observed_at() < at)
                    && retired.filter_reading(reading).is_none()
            })
        {
            self.post_compaction_estimate = None;
        }
    }

    pub(crate) fn set_reading_observed_at(&mut self, observed_at: Timestamp) {
        if let Some(tokens) = self.tokens.as_mut() {
            tokens.set_reading_observed_at(observed_at);
        }
    }
}

pub struct SessionContextInput<'a> {
    pub login_env: &'a std::collections::BTreeMap<String, String>,
    pub session_id: &'a str,
    pub model: Option<&'a str>,
    pub prior: Option<&'a record::AgentContextRecord>,
    pub pricing_cache_path: &'a Path,
    pub broker_socket: Option<&'a Path>,
}

#[derive(Default)]
pub struct SessionContextRefresh {
    pub local: Option<LocalContextRefresh>,
    pub observed: Option<AgentContext>,
    pub realtime_usage: Option<(
        crate::agents::AccountUsageIdentity,
        crate::AccountUsageSnapshot,
    )>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum FieldPatch<T> {
    #[default]
    Keep,
    Set(T),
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

#[derive(Clone, Debug, Default, PartialEq)]
pub enum LocalTokenPatch {
    #[default]
    Keep,
    PreserveEstablished(Option<AgentTokenUsage>),
    ReplaceCurrentPreservingSession(Option<AgentTokenUsage>),
}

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
    pub post_compaction_estimate: FieldPatch<reading::ContextReading>,
    pub turn_error: FieldPatch<AgentTurnError>,
    pub settle: FieldPatch<TurnSettle>,
    pub permission_settle: FieldPatch<PermissionSettle>,
    pub markers_advance: bool,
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
        match self.post_compaction_estimate {
            FieldPatch::Keep => {}
            FieldPatch::Set(reading) => {
                let mut usage = AgentTokenUsage::from_reading(reading);
                if reading.observed_at() == Timestamp::UNIX_EPOCH {
                    usage.set_reading_observed_at(observed_at);
                }
                context.post_compaction_estimate = Some(usage);
            }
            FieldPatch::Clear => context.post_compaction_estimate = None,
        }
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
                let mut rejected = false;
                if let Some(tokens) = incoming.as_mut() {
                    rejected =
                        merge_local_reading(prior, tokens, observed_at, fallback_reading_at, false);
                }
                preserve_established_tokens(prior, &mut incoming);
                if let Some(prior_fence) = prior.and_then(AgentTokenUsage::reading_observed_at) {
                    match incoming.as_mut() {
                        None => {
                            incoming = Some(AgentTokenUsage::cleared(prior_fence));
                        }
                        Some(tokens)
                            if !tokens.has_reading() && tokens.reading_observed_at().is_none() =>
                        {
                            tokens.clear_reading_at(prior_fence);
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
                    merge_local_reading(prior, tokens, observed_at, fallback_reading_at, true);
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
    observed_at: Timestamp,
    fallback_reading_at: Timestamp,
    clear_when_absent: bool,
) -> bool {
    let incoming_reading = tokens.reading_stamped_at(observed_at);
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
    let mut resolved = prior_tokens.clone();
    let outcome = resolved.apply_reading_update(update, fallback_reading_at);
    tokens.copy_reading_from(&resolved);
    if matches!(
        outcome,
        reading::ReadingUpdateOutcome::Rejected | reading::ReadingUpdateOutcome::Enriched
    ) {
        tokens.context_window_size = prior_tokens.context_window_size;
        return true;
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
        let outcome = preserved.apply_reading_update(
            reading::ReadingUpdate::ClearAt(observed_at),
            fallback_reading_at,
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

pub(super) fn clamp_pct(value: Option<f64>) -> Option<u8> {
    value
        .filter(|value| value.is_finite())
        .map(|value| value.round().clamp(0.0, 100.0) as u8)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentUsageCursor {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_call: Option<super::AgentUsageSummary>,
    pub transcript_path: String,
    pub offset: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub unpriced: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub book_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request: Option<PricedRequest>,
}

impl SubagentUsageCursor {
    pub fn display_cost(&self) -> Option<f64> {
        (!self.unpriced).then_some(self.cost_usd)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PricedRequest {
    pub key: String,
    pub cost_usd: f64,
    pub token_total: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_speed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubagentContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<super::AgentUsageSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Timestamp>,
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

#[derive(Clone, Debug, PartialEq)]
pub struct SubagentObservation {
    pub agent_id: String,
    pub context: SubagentContext,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModReport {
    pub session_id: String,
    pub mod_version: String,
    pub provider_version: Option<String>,
    pub subagents: Vec<SubagentObservation>,
    pub context: AgentContext,
    pub readings: bool,
    pub turn_report: bool,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentAccount {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provisional: bool,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub credentials: std::collections::BTreeMap<String, AgentAccount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "ProviderAccountScope::is_kind_wide")]
    pub scope: ProviderAccountScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metered: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials_updated_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at_ms: Option<u64>,
}

impl AgentAccount {
    pub fn is_undecided(&self) -> bool {
        self.provisional && self.sub_provider.is_none()
    }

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostCoverage {
    #[default]
    Session,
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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRateLimits {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<RateLimitWindow>,
}

impl AgentRateLimits {
    pub(crate) fn stamped_at(mut self, observed_at: Timestamp) -> Self {
        for window in &mut self.windows {
            window.observed_at.get_or_insert(observed_at);
        }
        self
    }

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateLimitWindowScope {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum RateLimitWindowKey {
    Duration(Option<u32>),
    Scope(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowAmount {
    pub used: u64,
    #[serde(deserialize_with = "deserialize_window_limit")]
    pub limit: u64,
}

impl WindowAmount {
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RateLimitWindowScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percentage: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<WindowAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "WindowSource::is_best_effort")]
    pub source: WindowSource,
    #[serde(default, skip_serializing_if = "is_false")]
    pub lifted: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub fixed_period: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowSource {
    Authoritative,
    #[default]
    BestEffort,
}

impl WindowSource {
    pub(super) fn is_best_effort(&self) -> bool {
        matches!(self, WindowSource::BestEffort)
    }

    pub(crate) fn is_authoritative(&self) -> bool {
        matches!(self, WindowSource::Authoritative)
    }
}

const NOT_STARTED_GRACE: SignedDuration = SignedDuration::from_secs(120);

const FRESH_WINDOW_USAGE_FLOOR: u8 = 1;

const PACE_ELAPSED_FLOOR: f64 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaceReading {
    pub ratio: f64,
    pub elapsed_share: f64,
}

impl PaceReading {
    pub fn past_floor(self) -> bool {
        self.elapsed_share >= PACE_ELAPSED_FLOOR
    }
}

impl RateLimitWindow {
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

    pub(crate) fn sub_cap_of(&self, parent: &Self) -> bool {
        self.scope.is_some()
            && parent.scope.is_none()
            && self.duration_mins.is_some()
            && self.duration_mins == parent.duration_mins
    }

    pub(crate) fn projected_at(self, now: Timestamp) -> Self {
        match (self.resets_at, self.duration_mins) {
            (Some(resets_at), Some(mins))
                if mins > 0 && self.scope.is_none() && resets_at <= now =>
            {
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

    fn rolled_reset(&self, resets_at: Timestamp, mins: u32, now: Timestamp) -> Option<Timestamp> {
        let period = SignedDuration::from_secs(i64::from(mins) * 60);
        let start = if self.fixed_period {
            let periods = now.duration_since(resets_at).as_secs() / period.as_secs();
            resets_at
                .checked_add(SignedDuration::from_secs(periods * period.as_secs()))
                .ok()?
        } else {
            now
        };
        start.checked_add(period).ok()
    }

    pub fn is_spent(&self) -> bool {
        self.used_percentage.is_some_and(|pct| pct >= 100)
    }

    pub(super) fn spent_with_future_reset(&self, now: Timestamp) -> bool {
        self.scope.is_none()
            && self.duration_mins.is_some_and(|mins| mins > 0)
            && self.is_spent()
            && self.resets_at.is_some_and(|reset| reset > now)
    }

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

    pub fn clock_not_begun(&self, now: Timestamp) -> bool {
        self.used_percentage.is_some()
            && (self.not_started(now)
                || (self.scope.is_none()
                    && self.resets_at.is_none()
                    && self.duration_mins.is_some()
                    && !self.is_spent()))
    }

    pub fn remaining_percentage(&self, now: Timestamp) -> Option<u8> {
        let raw = 100u8.saturating_sub(self.used_percentage?);
        Some(if self.clock_not_begun(now) { 100 } else { raw })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnErrorClass {
    PausedRateLimit,
    PausedSpendLimit,
    PausedOverloaded,
    Unknown,
    NotEntitled,
    #[default]
    Failed,
}

const TURN_ERROR_LABEL_MAX: usize = 200;

pub(in crate::agents) fn cap_turn_error_label(text: &str) -> Option<String> {
    let text = super::payload::non_empty_trimmed(text)?;
    Some(text.chars().take(TURN_ERROR_LABEL_MAX).collect())
}

impl TurnErrorClass {
    pub(crate) fn pauses_turn(self) -> bool {
        matches!(
            self,
            Self::PausedRateLimit | Self::PausedSpendLimit | Self::PausedOverloaded
        )
    }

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

    pub fn is_limit(self) -> bool {
        matches!(self, Self::PausedRateLimit | Self::PausedSpendLimit)
    }

    pub(in crate::agents) fn of_provider_error(verdict: Option<Self>, label: Option<&str>) -> Self {
        verdict.unwrap_or_else(|| Self::classify_label(label))
    }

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

pub(in crate::agents) fn names_spend_limit(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    lower.contains("spend limit") && !is_usage_cap_error(&lower)
}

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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentTurnError {
    #[serde(default, skip_serializing_if = "is_false")]
    pub ended_turn: bool,
    #[serde(default)]
    pub class: TurnErrorClass,
    pub at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refill_at: Option<Timestamp>,
}

impl AgentTurnError {
    pub(crate) fn is_own_text(&self, text: &str) -> bool {
        self.label.is_some() && self.label == cap_turn_error_label(text)
    }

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

    fn stamp_model(&mut self, prior: Option<&Self>, model_id: Option<&str>) {
        self.model = match prior {
            Some(prior) if prior.at >= self.at && prior.class == self.class => {
                prior.model.clone().or_else(|| model_id.map(str::to_owned))
            }
            _ => model_id.map(str::to_owned),
        };
    }
}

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
