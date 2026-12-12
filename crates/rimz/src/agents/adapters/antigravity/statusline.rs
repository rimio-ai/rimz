//! Tolerant projection of Antigravity CLI's custom-statusline JSON.

use jiff::Timestamp;
use serde_json::{Map, Value};

use crate::agents::context::{
    AgentAccount, AgentContext, AgentCurrentUsage, AgentTokenUsage, TurnSettle, TurnSettleOutcome,
    clamp_pct,
};
use crate::agents::hook_types::ProviderRest;
use crate::agents::payload::non_empty_trimmed;

/// Fault-tolerant borrowed view of Antigravity's statusline JSON object. Borrowing
/// the map lets any mistyped or `null` optional field drop alone at zero copy while
/// keeping `task_count`, `tool_confirmation_pending`, `quota`, and `subagents` raw.
#[derive(Clone, Copy, Debug)]
pub(super) struct StatuslinePayload<'a>(&'a Map<String, Value>);

fn str_field<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

fn u64_field(map: &Map<String, Value>, key: &str) -> Option<u64> {
    map.get(key).and_then(Value::as_u64)
}

fn f64_field(map: &Map<String, Value>, key: &str) -> Option<f64> {
    map.get(key).and_then(Value::as_f64)
}

/// Derive occupied context tokens from agy's reported fill percentage and window size.
/// Antigravity's `used_percentage` tracks its own total-context numerator rather than the
/// `current_usage` input sum, so publishing it as `current_context_tokens` keeps the card gauge
/// and every `used_tokens` reader aligned with what agy itself shows.
fn reported_context_tokens(used_pct: Option<f64>, window_size: Option<u64>) -> Option<u64> {
    let pct = used_pct?;
    let window = window_size.filter(|&size| size > 0)?;
    Some((pct.clamp(0.0, 100.0) * window as f64 / 100.0).round() as u64)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Qualifier {
    Effort(&'static str),
    Thinking,
}

/// A selector label split from its recognized trailing qualifier (`Gemini 4 Neon (High)`).
/// A model variant (`Orchestrator (Neon)`) is no qualifier.
fn split_qualifier(label: &str) -> Option<(&str, Qualifier)> {
    let without_close = label.trim().strip_suffix(')')?;
    let open = without_close.rfind('(')?;
    let raw = &without_close[open + 1..];
    let qualifier = if raw.eq_ignore_ascii_case("thinking") {
        Qualifier::Thinking
    } else if raw.eq_ignore_ascii_case("extra high") {
        Qualifier::Effort("xhigh")
    } else {
        Qualifier::Effort(
            super::EFFORT_LEVELS
                .iter()
                .copied()
                .find(|level| raw.eq_ignore_ascii_case(level))?,
        )
    };
    let base = without_close[..open].trim();
    (!base.is_empty()).then_some((base, qualifier))
}

impl<'a> StatuslinePayload<'a> {
    pub(super) fn from_value(payload: &'a Value) -> Option<Self> {
        payload.as_object().map(Self)
    }

    pub(super) fn conversation_id(self) -> Option<String> {
        str_field(self.0, "conversation_id")
            .and_then(non_empty_trimmed)
            .or_else(|| str_field(self.0, "conversationId").and_then(non_empty_trimmed))
    }

    pub(super) fn tool_confirmation_pending(self) -> bool {
        self.0.get("tool_confirmation_pending") == Some(&Value::Bool(true))
    }

    pub(super) fn root_permission_ask_pending(self) -> bool {
        self.tool_confirmation_pending()
            && str_field(self.0, "agent_state")
                .is_some_and(|state| state.trim().eq_ignore_ascii_case("tool_use"))
            && !self.has_live_subagent()
    }

    pub(super) fn permission_granted_mode(self) -> Option<crate::agents::PermissionMode> {
        (str_field(self.0, "cycle_mode") == Some("auto"))
            .then_some(crate::agents::PermissionMode::Auto)
    }

    /// agy reads `idle` with no background task (`task_count` absent, `null`, or `0`)
    /// and no pending tool confirmation (`tool_confirmation_pending` absent, `null`, or `false`).
    pub(super) fn at_rest(self) -> bool {
        let no_tasks = match self.0.get("task_count") {
            None | Some(Value::Null) => true,
            Some(value) => value.as_u64() == Some(0),
        };
        let no_confirmation = matches!(
            self.0.get("tool_confirmation_pending"),
            None | Some(Value::Null) | Some(Value::Bool(false))
        );
        str_field(self.0, "agent_state")
            .is_some_and(|state| state.trim().eq_ignore_ascii_case("idle"))
            && no_tasks
            && no_confirmation
    }

    /// Whether the payload lists any native subagent whose status is anything
    /// other than `completed` (an unknown status, missing status, or non-array
    /// value counts as live).
    fn has_live_subagent(self) -> bool {
        match self.0.get("subagents") {
            None | Some(Value::Null) => false,
            Some(Value::Array(entries)) => entries.iter().any(|entry| {
                !entry
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|status| status.trim().eq_ignore_ascii_case("completed"))
            }),
            Some(_) => true,
        }
    }

    /// What this statusline payload establishes about its conversation resting:
    /// `None` unless [`Self::at_rest`] holds; `Complete` when no native subagent
    /// is live either, and `Foreground` while any native subagent may still run.
    pub(super) fn provider_rest(self) -> Option<ProviderRest> {
        if !self.at_rest() {
            return None;
        }
        Some(if self.has_live_subagent() {
            ProviderRest::Foreground
        } else {
            ProviderRest::Complete
        })
    }

    pub(super) fn into_context(self, source: &str, observed_at: Timestamp) -> AgentContext {
        let model = self.0.get("model").and_then(Value::as_object);
        let raw_display = model
            .and_then(|m| str_field(m, "display_name"))
            .and_then(non_empty_trimmed);
        let display_split = raw_display.as_deref().and_then(split_qualifier);
        let model_id = model
            .and_then(|m| str_field(m, "id"))
            .filter(|id| !id.trim().is_empty())
            .map(ToOwned::to_owned);
        // agy sends the selector label as `model.id`; its qualifier is the effort, and stands in
        // for the display name's when that carries none.
        let id_split = model_id.as_deref().and_then(split_qualifier);
        let (label_effort, thinking_enabled) = match display_split.or(id_split).map(|(_, q)| q) {
            Some(Qualifier::Effort(level)) => (Some(level.to_owned()), None),
            Some(Qualifier::Thinking) => (None, Some(true)),
            None => (None, None),
        };
        let model_display_name = display_split
            .map(|(base, _)| base.to_owned())
            .or(raw_display);
        let base_id = id_split.map(|(base, _)| base.to_owned());
        let effort = model
            .and_then(|m| str_field(m, "effort"))
            .and_then(non_empty_trimmed)
            .map(|effort| effort.to_ascii_lowercase())
            .or(label_effort);
        let settle = self
            .tool_confirmation_pending()
            .then(|| TurnSettle::new(observed_at, TurnSettleOutcome::NativeWait));
        let cw = self.0.get("context_window").and_then(Value::as_object);
        let cu = cw
            .and_then(|c| c.get("current_usage"))
            .and_then(Value::as_object);
        let usage = AgentCurrentUsage {
            input_tokens: cu.and_then(|u| u64_field(u, "input_tokens")),
            output_tokens: cu.and_then(|u| u64_field(u, "output_tokens")),
            cache_creation_input_tokens: cu
                .and_then(|u| u64_field(u, "cache_creation_input_tokens")),
            cache_read_input_tokens: cu.and_then(|u| u64_field(u, "cache_read_input_tokens")),
        };
        let current_usage = (usage.input_tokens.is_some()
            || usage.output_tokens.is_some()
            || usage.cache_creation_input_tokens.is_some()
            || usage.cache_read_input_tokens.is_some())
        .then_some(usage);
        let window_size = cw.and_then(|c| u64_field(c, "context_window_size"));
        let used_pct = cw.and_then(|c| f64_field(c, "used_percentage"));
        let remaining_pct = cw.and_then(|c| f64_field(c, "remaining_percentage"));
        let tokens = (window_size.is_some()
            || used_pct.is_some()
            || remaining_pct.is_some()
            || current_usage.is_some())
        .then(|| AgentTokenUsage {
            context_window_size: window_size,
            used_percentage: clamp_pct(used_pct),
            remaining_percentage: clamp_pct(remaining_pct),
            current_context_tokens: reported_context_tokens(used_pct, window_size),
            current_usage,
            session_usage: None,
            ..AgentTokenUsage::default()
        });
        let plan = str_field(self.0, "plan_tier").and_then(non_empty_trimmed);
        let account_id = str_field(self.0, "email").and_then(non_empty_trimmed);
        let account = (plan.is_some() || account_id.is_some()).then(|| AgentAccount {
            plan,
            account_id,
            metered: Some(true),
            ..AgentAccount::default()
        });
        let agent_version = str_field(self.0, "version").and_then(non_empty_trimmed);
        AgentContext {
            model_id: base_id.or(model_id),
            model_display_name,
            effort,
            thinking_enabled,
            agent_version,
            tokens,
            account,
            rate_limits: self
                .0
                .get("quota")
                .and_then(|quota| super::usage::statusline_windows(quota, observed_at)),
            settle,
            ..AgentContext::new(source, observed_at)
        }
    }
}
