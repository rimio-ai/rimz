use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::agents::{
    AgentCost, AgentSpec, AgentTokenUsage, LocalContextRefresh, LocalSpendFold, TranscriptStat,
};
use crate::ids::{AgentKind, AgentSessionId};

use super::{AgentAccount, AgentContext, FieldPatch};

#[cfg(any(test, feature = "testkit"))]
mod fixture;

/// A session's context sidecar: the normalized record plus the
/// `(kind, agent_id)` it is filed under, so a read can confirm the key — and
/// shrug off a digest collision — instead of trusting the filename.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentContextRecord {
    pub kind: AgentKind,
    pub agent_id: AgentSessionId,
    pub context: AgentContext,
    /// When app-server/account-scoped context was last observed. Local transcript
    /// pushes bump `context.observed_at`, so app-server throttles use this stamp
    /// instead of the whole-record freshness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limits_observed_at: Option<Timestamp>,
    /// When a rich-context transport (`apply_context_refresh`, the statusline
    /// push) last wrote this record. Local refreshes bump `context.observed_at`
    /// without touching this stamp, so a local patch with
    /// `LocalContextPatch::model_yields_to_rich` leaves model fields alone once
    /// a statusline push has landed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rich_observed_at: Option<Timestamp>,
    /// Transcript, rollout, or telemetry file used for the latest local context refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// Stat gate for [`Self::transcript_path`], letting high-frequency hooks skip
    /// an unchanged tail without parsing it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_stat: Option<TranscriptStat>,
    /// Independent stat gate for the model catalog and provider config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context_limits_key: Option<ModelContextLimitsKey>,
    /// Resumable per-request pricing state for the local transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend_fold: Option<LocalSpendFold>,
    /// The readings a mod report has carried for this session. From then on a
    /// statusline push leaves each as stored, whether it carries one or not.
    #[serde(default, skip_serializing_if = "ModReadings::is_empty")]
    mod_readings: ModReadings,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) permission_ask_pending: bool,
}

/// Each reading the mod owns once a report carried it: the model (id and
/// display name), the provider version, the token split, and the
/// current-window count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct ModReadings {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    model: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    version: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    split: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    tokens: bool,
}

impl ModReadings {
    fn carried_by(context: &AgentContext) -> Self {
        let tokens = context.tokens.as_ref();
        Self {
            model: context.model_id.is_some(),
            version: context.agent_version.is_some(),
            split: tokens.is_some_and(|tokens| tokens.current_usage.is_some()),
            tokens: tokens.is_some_and(|tokens| tokens.current_context_tokens.is_some()),
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn union(self, other: Self) -> Self {
        Self {
            model: self.model || other.model,
            version: self.version || other.version,
            split: self.split || other.split,
            tokens: self.tokens || other.tokens,
        }
    }

    /// Put each owned reading of `stored` over what `incoming` carries.
    fn keep(self, stored: &AgentContext, incoming: &mut AgentContext) {
        if self.model {
            incoming.model_id.clone_from(&stored.model_id);
            incoming
                .model_display_name
                .clone_from(&stored.model_display_name);
        }
        if self.version {
            incoming.agent_version.clone_from(&stored.agent_version);
        }
        let stored_tokens = stored.tokens.as_ref();
        let split = stored_tokens.and_then(|tokens| tokens.current_usage.clone());
        let count = stored_tokens.and_then(|tokens| tokens.current_context_tokens);
        if (self.split && split.is_some()) || (self.tokens && count.is_some()) {
            incoming.tokens.get_or_insert_with(AgentTokenUsage::default);
        }
        let Some(tokens) = incoming.tokens.as_mut() else {
            return;
        };
        if self.split {
            tokens.current_usage = split;
        }
        if self.tokens {
            tokens.current_context_tokens = count;
        }
    }
}

/// Inputs used by the last local model-limits read, kept off the snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelContextLimitsKey {
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<TranscriptStat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<TranscriptStat>,
}

impl AgentContextRecord {
    pub fn new(kind: &str, agent_id: &str, context: AgentContext) -> Self {
        Self {
            kind: AgentKind::new_unchecked(kind),
            agent_id: agent_id.into(),
            context,
            rate_limits_observed_at: None,
            rich_observed_at: None,
            transcript_path: None,
            transcript_stat: None,
            model_context_limits_key: None,
            spend_fold: None,
            mod_readings: ModReadings::default(),
            permission_ask_pending: false,
        }
    }

    pub(crate) fn apply_observation(
        &mut self,
        existed: bool,
        kind: &str,
        observation: &super::ContextObservation,
        owner_started_at: Option<Timestamp>,
        mut on_event: impl FnMut(&'static str) -> bool,
    ) -> bool {
        let observed_at = observation.context.observed_at;
        let prior_observed_at = self.rich_observed_at.or(self
            .permission_ask_pending
            .then_some(self.context.observed_at));
        if existed && prior_observed_at.is_some_and(|prior| observed_at < prior) {
            return false;
        }
        let had_permission_ask = existed && self.permission_ask_pending;
        let permission_edge = observation
            .provider_permission_pending
            .is_some_and(|pending| {
                (pending && !had_permission_ask)
                    || (!pending && had_permission_ask && !observation.provider_at_rest)
            });
        let permission_appended =
            !permission_edge || on_event(crate::agents::PROVIDER_PERMISSION_ASK_EVENT);
        let rest_appended =
            !observation.provider_at_rest || on_event(crate::agents::PROVIDER_REST_EVENT);
        let next_pending = match observation.provider_permission_pending {
            Some(pending) if permission_edge => {
                if permission_appended {
                    pending
                } else {
                    had_permission_ask
                }
            }
            Some(false) if had_permission_ask && observation.provider_at_rest => !rest_appended,
            Some(pending) => pending,
            None => false,
        };
        self.apply_context_refresh(
            kind,
            observation.agent_id.as_str(),
            observation.context.clone(),
            owner_started_at,
            observation.turn_error_observed,
        );
        self.permission_ask_pending = next_pending;
        true
    }

    pub(crate) fn apply_context_refresh(
        &mut self,
        kind: &str,
        agent_id: &str,
        context: AgentContext,
        owner_started_at: Option<Timestamp>,
        turn_error_observed: bool,
    ) -> bool {
        let mut context = context;
        self.mod_readings.keep(&self.context, &mut context);
        self.stamp_incoming_windows(&mut context, owner_started_at);
        context.account = self.stamped_account(context.account, context.observed_at);
        if !turn_error_observed && context.turn_error.is_none() {
            context.turn_error.clone_from(&self.context.turn_error);
        }
        let model_id = context.model_id.clone().or(self.context.model_id.clone());
        if let Some(error) = &mut context.turn_error {
            error.stamp_model(self.context.turn_error.as_ref(), model_id.as_deref());
        }
        context.turn_opened_by = self.context.turn_opened_by.clone();
        context.last_cache_write = self.context.last_cache_write;
        context.recorded_request_at = self.context.recorded_request_at;
        context.unstopped_rest_at = self.context.latest_unstopped_rest();
        context.post_compaction_tokens = self.context.post_compaction_tokens;
        context.permission_settle = self.context.permission_settle;
        context.wait_observed_at = self.context.wait_observed_at;
        let model_context_limits_key = if context.model_context_limits.is_none() {
            context
                .model_context_limits
                .clone_from(&self.context.model_context_limits);
            self.model_context_limits_key.clone()
        } else {
            None
        };
        if context.cost.is_none() {
            context.cost.clone_from(&self.context.cost);
        }
        let prior_session_usage = self
            .context
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.session_usage.clone());
        if let Some(prior_session_usage) = prior_session_usage {
            let tokens = context.tokens.get_or_insert_with(AgentTokenUsage::default);
            super::merge_session_usage(&mut tokens.session_usage, Some(prior_session_usage));
        }
        let rich_observed_at = context.observed_at;
        let mut next = Self::new(kind, agent_id, context);
        next.rich_observed_at = Some(rich_observed_at);
        next.model_context_limits_key = model_context_limits_key;
        next.transcript_path.clone_from(&self.transcript_path);
        next.spend_fold.clone_from(&self.spend_fold);
        next.mod_readings = self.mod_readings;
        *self = next;
        true
    }

    /// Merge a provider-native turn-error marker into this sidecar record.
    ///
    /// Returns `false` when the stamped marker matches what is already stored.
    pub(crate) fn merge_turn_error(
        &mut self,
        kind: &str,
        mut marker: super::AgentTurnError,
        observed_at: Timestamp,
    ) -> bool {
        marker.stamp_model(
            self.context.turn_error.as_ref(),
            self.context.model_id.as_deref(),
        );
        if self.context.turn_error.as_ref() == Some(&marker) {
            return false;
        }
        self.context.source = kind.to_owned();
        self.context.unstopped_rest_at = self.context.latest_unstopped_rest();
        self.context.turn_error = Some(marker);
        self.context.observed_at = observed_at;
        true
    }

    /// Date the best-effort windows of an incoming reading: a sidecar's first
    /// windows are floored at the owner process's start, and a window whose
    /// content is unchanged keeps the prior stamp.
    fn stamp_incoming_windows(
        &self,
        context: &mut AgentContext,
        owner_started_at: Option<Timestamp>,
    ) {
        let first_observed_at = self
            .context
            .rate_limits
            .as_ref()
            .is_none_or(|limits| limits.windows.is_empty())
            .then_some(owner_started_at)
            .flatten()
            .map(|start| context.observed_at.min(start));
        for window in context
            .rate_limits
            .iter_mut()
            .flat_map(|limits| &mut limits.windows)
        {
            if window.source.is_authoritative() {
                continue;
            }
            if let Some(first_observed_at) = first_observed_at {
                window.observed_at = Some(first_observed_at);
                continue;
            }
            let prior = self.context.rate_limits.as_ref().and_then(|limits| {
                limits
                    .windows
                    .iter()
                    .find(|prior| prior.key() == window.key())
            });
            if let Some(prior) = prior
                && prior.observed_at.is_some()
                && prior.used_percentage == window.used_percentage
                && prior.resets_at == window.resets_at
            {
                window.observed_at = prior.observed_at;
            }
        }
    }

    /// Merge a mod reading through the sparse observed merge: what it carries
    /// replaces, what it omits stands (the statusline's effort, and its split
    /// and model until the mod carries them), cost only rises, and its windows
    /// are dated as a statusline push dates them. Each of the model, version,
    /// split and count it carries is marked the mod's (see [`ModReadings`]),
    /// and a model it carries retires the statusline's display name. A reading
    /// with a window and no count follows a compaction and retires the stored
    /// count and split. A resting-turn marker lands only when its transcript
    /// stamp is newer than the stored one of its kind, so a scan of a stale
    /// tail never moves a marker backwards.
    pub(crate) fn merge_mod_reading(
        &mut self,
        kind: &str,
        mut context: AgentContext,
        owner_started_at: Option<Timestamp>,
    ) -> bool {
        self.stamp_incoming_windows(&mut context, owner_started_at);
        let stored_settle = self.context.settle.as_ref().map(|settle| settle.at);
        if context.settle.as_ref().map(|settle| settle.at) <= stored_settle {
            context.settle = None;
        }
        let stored_error = self.context.turn_error.as_ref().map(|error| error.at);
        if context.turn_error.as_ref().map(|error| error.at) <= stored_error {
            context.turn_error = None;
        }
        let carried = ModReadings::carried_by(&context);
        let marks = self.mod_readings.union(carried);
        let mut changed = marks != self.mod_readings;
        self.mod_readings = marks;
        if carried.model {
            changed |= self.context.model_display_name.take().is_some();
        }
        let compacted = context.tokens.as_ref().is_some_and(|tokens| {
            tokens.context_window_size.is_some() && tokens.current_context_tokens.is_none()
        });
        if compacted && let Some(stored) = self.context.tokens.as_mut() {
            changed |= stored.current_context_tokens.take().is_some();
            changed |= stored.current_usage.take().is_some();
        }
        let observed_at = context.observed_at;
        self.merge_observed(kind, context, observed_at) || changed
    }

    /// Stamp an incoming account with the instant its source read it. A re-read
    /// of unchanged facts takes the new instant too: a pane that outlives a
    /// logout states its account again, and only a reading from after the
    /// identity floor can restore it.
    pub(crate) fn stamped_account(
        &self,
        incoming: Option<AgentAccount>,
        read_at: Timestamp,
    ) -> Option<AgentAccount> {
        let mut incoming = incoming?;
        incoming.read_at_ms = Some(read_at.as_millisecond().max(0) as u64);
        Some(incoming)
    }

    pub(crate) fn apply_local_refresh(
        &mut self,
        definition: &AgentSpec,
        mut refresh: LocalContextRefresh,
        observed_at: Timestamp,
    ) -> bool {
        self.context.source = definition.kind.to_owned();
        self.context.unstopped_rest_at = self.context.latest_unstopped_rest();
        if refresh.context.model_yields_to_rich && self.rich_observed_at.is_some() {
            refresh.context.model_id = FieldPatch::Keep;
            refresh.context.model_display_name = FieldPatch::Keep;
            refresh.context.effort = FieldPatch::Keep;
        }
        refresh.context.apply(&mut self.context, definition);
        self.context.observed_at = observed_at;
        refresh.spend_fold.apply(&mut self.spend_fold);
        if let Some(session_usage) = self
            .spend_fold
            .as_ref()
            .and_then(LocalSpendFold::session_usage)
        {
            let tokens = self
                .context
                .tokens
                .get_or_insert_with(AgentTokenUsage::default);
            super::merge_session_usage(&mut tokens.session_usage, Some(session_usage));
        }
        self.transcript_path = refresh.transcript_path;
        self.transcript_stat = refresh.transcript_stat;
        self.model_context_limits_key = refresh.model_context_limits_key;
        true
    }

    pub(crate) fn merge_observed(
        &mut self,
        kind: &str,
        mut context: AgentContext,
        observed_at: Timestamp,
    ) -> bool {
        let model_id = context.model_id.clone().or(self.context.model_id.clone());
        if let Some(error) = &mut context.turn_error {
            error.stamp_model(self.context.turn_error.as_ref(), model_id.as_deref());
        }
        context.account = self.stamped_account(context.account, observed_at);
        self.context.unstopped_rest_at = self.context.latest_unstopped_rest();
        let mut changed = false;
        macro_rules! merge_optional {
            ($field:ident) => {
                if let Some(value) = context.$field
                    && self.context.$field.as_ref() != Some(&value)
                {
                    self.context.$field = Some(value);
                    changed = true;
                }
            };
        }
        merge_optional!(session_name);
        merge_optional!(session_preview);
        merge_optional!(model_display_name);
        merge_optional!(thinking_enabled);
        merge_optional!(output_style);
        merge_optional!(vim_mode);
        merge_optional!(agent_version);
        merge_optional!(exceeds_200k_tokens);
        merge_optional!(pr);
        merge_optional!(account);
        merge_optional!(turn_error);
        merge_optional!(settle);
        if context.model_id.is_some()
            && context.model_id != self.context.model_id
            && context.model_provider.is_none()
            && self.context.model_provider.is_some()
        {
            self.context.model_provider = None;
            changed = true;
        }
        merge_optional!(model_id);
        merge_optional!(model_provider);
        merge_optional!(effort);
        merge_optional!(fast);
        merge_optional!(last_cache_write);
        if context.sub_provider.is_some() && context.sub_provider != self.context.sub_provider {
            self.context.rate_limits = None;
            self.rate_limits_observed_at = None;
        }
        merge_optional!(sub_provider);
        if let Some(rate_limits) = context.rate_limits
            && self.context.rate_limits.as_ref() != Some(&rate_limits)
        {
            self.context.rate_limits = Some(rate_limits);
            self.rate_limits_observed_at = Some(observed_at);
            changed = true;
        }
        if let Some(tokens) = context.tokens {
            changed |= merge_observed_tokens(&mut self.context.tokens, tokens);
        }
        if let Some(cost) = context.cost
            && let Some(total_cost_usd) = cost.total_cost_usd
        {
            let prior_total_cost = self
                .context
                .cost
                .as_ref()
                .and_then(|cost| cost.total_cost_usd);
            if prior_total_cost.is_none_or(|prior| total_cost_usd >= prior) {
                changed |= merge_observed_cost(&mut self.context.cost, cost, total_cost_usd);
            }
        }
        if changed {
            self.context.source = kind.to_owned();
            self.context.observed_at = observed_at;
        }
        changed
    }
}

fn merge_observed_tokens(prior: &mut Option<AgentTokenUsage>, incoming: AgentTokenUsage) -> bool {
    let target = prior.get_or_insert_with(AgentTokenUsage::default);
    let before = target.clone();
    if incoming.context_window_size.is_some() {
        target.context_window_size = incoming.context_window_size;
    }
    if incoming.used_percentage.is_some() {
        target.used_percentage = incoming.used_percentage;
    }
    if incoming.remaining_percentage.is_some() {
        target.remaining_percentage = incoming.remaining_percentage;
    }
    if incoming.current_context_tokens.is_some() {
        target.current_context_tokens = incoming.current_context_tokens;
    }
    if let Some(current_usage) = incoming.current_usage {
        target.current_usage = Some(current_usage);
    }
    super::merge_session_usage(&mut target.session_usage, incoming.session_usage);
    *target != before
}

fn merge_observed_cost(
    prior: &mut Option<AgentCost>,
    incoming: AgentCost,
    total_cost_usd: f64,
) -> bool {
    let target = prior.get_or_insert_with(AgentCost::default);
    let before = target.clone();
    target.total_cost_usd = Some(total_cost_usd);
    target.coverage = incoming.coverage;
    if incoming.total_duration_ms.is_some() {
        target.total_duration_ms = incoming.total_duration_ms;
    }
    if incoming.total_api_duration_ms.is_some() {
        target.total_api_duration_ms = incoming.total_api_duration_ms;
    }
    if incoming.total_lines_added.is_some() {
        target.total_lines_added = incoming.total_lines_added;
    }
    if incoming.total_lines_removed.is_some() {
        target.total_lines_removed = incoming.total_lines_removed;
    }
    *target != before
}
