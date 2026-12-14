use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::reading;
use super::{AgentCurrentUsage, AgentSessionUsage, is_false};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentTokenUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    used_percentage: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current_usage: Option<AgentCurrentUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_usage: Option<AgentSessionUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reading_shape: Option<reading::ReadingShapeMarker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    used_percentage_exact: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reading_observed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "is_false")]
    reading_is_estimate: bool,
}

impl AgentTokenUsage {
    pub(crate) fn from_reading(reading: reading::ContextReading) -> Self {
        let mut usage = Self::default();
        usage.write_reading(reading);
        usage
    }

    pub(super) fn from_legacy_post_compaction_tokens(tokens: u64) -> Self {
        Self {
            current_context_tokens: Some(tokens),
            reading_shape: Some(reading::ReadingShapeMarker::OccupancyProviderFigure),
            reading_is_estimate: true,
            ..Self::default()
        }
    }

    pub(crate) fn cleared(observed_at: Timestamp) -> Self {
        let mut usage = Self::default();
        usage.clear_reading_at(observed_at);
        usage
    }

    pub(crate) fn with_context_window(mut self, window: Option<u64>) -> Self {
        self.context_window_size = window;
        self
    }

    pub(crate) fn with_session_usage(mut self, session_usage: Option<AgentSessionUsage>) -> Self {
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

    #[cfg(test)]
    pub(crate) const fn reading_shape(&self) -> Option<reading::ReadingShapeMarker> {
        self.reading_shape
    }

    pub(crate) const fn reading_observed_at(&self) -> Option<Timestamp> {
        self.reading_observed_at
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

    pub(in crate::agents) fn clear_unpaired_call(&mut self) {
        self.current_usage = None;
    }

    pub(in crate::agents) fn explicit_clear_at(&self) -> Option<Timestamp> {
        (self.reading_shape.is_none() && !self.has_reading_payload_fields())
            .then_some(self.reading_observed_at)
            .flatten()
    }

    pub(super) fn reading_stamped_at(
        &mut self,
        observed_at: Timestamp,
    ) -> Option<reading::ContextReading> {
        let reading = self.decode_reading(observed_at).reading?;
        self.reading_observed_at.get_or_insert(observed_at);
        Some(reading)
    }

    pub(super) fn reading_rejected(
        &self,
        update: reading::ReadingUpdate,
        fallback_observed_at: Timestamp,
    ) -> bool {
        let mut stored = self.decode_reading(fallback_observed_at).reading;
        let mut fence = self.reading_observed_at;
        update.apply(&mut stored, &mut fence) == reading::ReadingUpdateOutcome::Rejected
    }

    pub(super) fn apply_reading_update(
        &mut self,
        update: reading::ReadingUpdate,
        fallback_observed_at: Timestamp,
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
                    self.write_reading(reading);
                    reading::ReadingUpdateOutcome::Applied
                }
                _ => reading::ReadingUpdateOutcome::Unchanged,
            },
            reading::ReadingUpdateOutcome::Applied => {
                match current {
                    Some(reading) => {
                        self.write_reading(reading);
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

    pub(in crate::agents) fn set_reading_observed_at(&mut self, observed_at: Timestamp) {
        if self.has_any_reading_field() {
            self.reading_observed_at = Some(observed_at);
        }
    }

    #[cfg(test)]
    pub(in crate::agents) fn remap_reading_observed_at(&mut self, from: Timestamp, to: Timestamp) {
        if self.reading_observed_at == Some(from) {
            self.reading_observed_at = Some(to);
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

    fn has_any_reading_field(&self) -> bool {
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

    #[cfg(test)]
    pub(crate) fn from_call_split(
        fresh: Option<u64>,
        cache_write: Option<u64>,
        cache_read: Option<u64>,
        output: Option<u64>,
    ) -> Self {
        let call = reading::CallSplit::new(fresh, cache_write, cache_read, output)
            .expect("test call split must include an input bucket");
        Self::from_reading(reading::ContextReading::from_call(
            call,
            Timestamp::UNIX_EPOCH,
        ))
    }

    #[cfg(test)]
    pub(crate) fn from_tokens(tokens: u64) -> Self {
        Self::from_reading(reading::ContextReading::occupancy_only(
            reading::Occupancy::tokens(tokens),
            reading::OccupancyMeasure::CallInput,
            Timestamp::UNIX_EPOCH,
        ))
    }

    #[cfg(test)]
    pub(crate) fn from_percent(percent: u8) -> Self {
        Self::from_reading(reading::ContextReading::occupancy_only(
            reading::Occupancy::percent_u8(percent),
            reading::OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        ))
    }

    #[cfg(test)]
    pub(crate) fn with_observed_at(mut self, observed_at: Timestamp) -> Self {
        self.set_reading_observed_at(observed_at);
        self
    }

    #[cfg(test)]
    pub(crate) fn set_tokens(&mut self, tokens: u64) {
        self.write_reading(reading::ContextReading::occupancy_only(
            reading::Occupancy::tokens(tokens),
            reading::OccupancyMeasure::CallInput,
            Timestamp::UNIX_EPOCH,
        ));
    }

    #[cfg(test)]
    pub(crate) fn set_percent(&mut self, percent: u8) {
        self.write_reading(reading::ContextReading::occupancy_only(
            reading::Occupancy::percent_u8(percent),
            reading::OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        ));
    }

    #[cfg(test)]
    pub(crate) fn set_call_split(
        &mut self,
        fresh: Option<u64>,
        cache_write: Option<u64>,
        cache_read: Option<u64>,
        output: Option<u64>,
    ) {
        let call = reading::CallSplit::new(fresh, cache_write, cache_read, output)
            .expect("test call split must include an input bucket");
        self.write_reading(reading::ContextReading::from_call(
            call,
            Timestamp::UNIX_EPOCH,
        ));
    }

    #[cfg(test)]
    pub(crate) fn reading_tokens(&self) -> Option<u64> {
        self.reading()
            .and_then(reading::ContextReading::occupancy_tokens)
    }

    #[cfg(test)]
    pub(crate) fn reading_percent(&self) -> Option<u8> {
        self.reading().and_then(|reading| {
            reading
                .occupancy_percent()
                .or_else(|| reading.companion_percent())
                .map(reading::round_percent)
        })
    }

    #[cfg(test)]
    pub(crate) fn reading_call(&self) -> Option<reading::CallSplit> {
        self.reading().and_then(reading::ContextReading::call)
    }
}
