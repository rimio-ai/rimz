//! Tolerant projection of Grok Build 2.0.x `[ui.status_line]` stdin JSON.

use jiff::Timestamp;
use serde_json::{Map, Value};

use crate::agents::context::reading::{
    ContextReading, Occupancy, OccupancyMeasure, positive_window,
};
use crate::agents::context::{AgentContext, AgentTokenUsage};
use crate::agents::payload::non_empty_trimmed;

/// Fault-tolerant borrowed view of Grok's statusline JSON object. Borrowing the
/// map lets any mistyped or `null` optional field drop alone at zero copy.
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

impl<'a> StatuslinePayload<'a> {
    pub(super) fn from_value(payload: &'a Value) -> Option<Self> {
        payload.as_object().map(Self)
    }

    /// Timer runs (`refresh_interval`) reuse the last state payload; persisting
    /// one would replay stale tokens or model over a newer local refresh.
    pub(super) fn is_refresh_interval(self) -> bool {
        str_field(self.0, "trigger").map(str::trim) == Some("refresh_interval")
    }

    pub(super) fn session_id(self) -> Option<String> {
        str_field(self.0, "session_id").and_then(non_empty_trimmed)
    }

    pub(super) fn into_context(self, source: &str, observed_at: Timestamp) -> AgentContext {
        let model = self.0.get("model").and_then(Value::as_object);
        let model_id = model
            .and_then(|m| str_field(m, "id"))
            .and_then(non_empty_trimmed);
        let model_display_name = model
            .and_then(|m| str_field(m, "display_name"))
            .and_then(non_empty_trimmed);
        let effort = self
            .0
            .get("effort")
            .and_then(Value::as_object)
            .and_then(|e| str_field(e, "level"))
            .and_then(non_empty_trimmed);
        let agent_version = str_field(self.0, "version").and_then(non_empty_trimmed);
        let session_preview = str_field(self.0, "session_name").and_then(non_empty_trimmed);

        let cw = self.0.get("context_window").and_then(Value::as_object);
        let context_window_size = cw.and_then(|c| u64_field(c, "context_window_size"));
        let current_context_tokens = cw.and_then(|c| u64_field(c, "context_tokens"));
        let raw_pct = cw
            .and_then(|c| f64_field(c, "used_percentage"))
            .filter(|pct| pct.is_finite())
            .map(|pct| pct.clamp(0.0, 100.0));
        let occupancy = current_context_tokens
            .map(Occupancy::tokens)
            .or_else(|| raw_pct.and_then(Occupancy::percent));
        let companion = raw_pct.filter(|_| {
            positive_window(context_window_size).is_none() && current_context_tokens.is_some()
        });
        let reading = occupancy.map(|occ| {
            ContextReading::occupancy_only(occ, OccupancyMeasure::ProviderFigure, observed_at)
                .with_optional_companion_percent(companion)
        });

        // `session_usage` is intentionally not mapped here: `usage.json` is the
        // single home for session totals because it splits reasoning tokens and
        // excludes inherited fork turns at the same turn-boundary cadence.
        let tokens = match reading {
            Some(reading) => Some(
                AgentTokenUsage::from_reading(reading).with_context_window(context_window_size),
            ),
            None if context_window_size.is_some() => {
                Some(AgentTokenUsage::default().with_context_window(context_window_size))
            }
            None => None,
        };

        AgentContext {
            session_preview,
            model_id,
            model_display_name,
            effort,
            agent_version,
            tokens,
            ..AgentContext::new(source, observed_at)
        }
    }
}
