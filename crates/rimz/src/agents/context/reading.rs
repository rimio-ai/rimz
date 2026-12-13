use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{AgentCurrentUsage, AgentTokenUsage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallSplit {
    fresh_input: Option<u64>,
    cache_write: Option<u64>,
    cache_read: Option<u64>,
    output: Option<u64>,
    input_sum: u64,
}

impl CallSplit {
    pub(crate) fn new(
        fresh_input: Option<u64>,
        cache_write: Option<u64>,
        cache_read: Option<u64>,
        output: Option<u64>,
    ) -> Option<Self> {
        if fresh_input.is_none() && cache_write.is_none() && cache_read.is_none() {
            return None;
        }
        let input_sum = fresh_input
            .unwrap_or(0)
            .checked_add(cache_write.unwrap_or(0))?
            .checked_add(cache_read.unwrap_or(0))?;
        Some(Self {
            fresh_input,
            cache_write,
            cache_read,
            output,
            input_sum,
        })
    }

    pub(in crate::agents) fn from_current_usage(usage: &AgentCurrentUsage) -> Option<Self> {
        Self::new(
            usage.input_tokens,
            usage.cache_creation_input_tokens,
            usage.cache_read_input_tokens,
            usage.output_tokens,
        )
    }

    pub const fn input_tokens(self) -> u64 {
        self.input_sum
    }

    pub(crate) const fn fresh_input(self) -> u64 {
        match self.fresh_input {
            Some(value) => value,
            None => 0,
        }
    }

    pub(crate) const fn cache_write(self) -> u64 {
        match self.cache_write {
            Some(value) => value,
            None => 0,
        }
    }

    pub(crate) const fn cache_read(self) -> u64 {
        match self.cache_read {
            Some(value) => value,
            None => 0,
        }
    }

    pub(crate) const fn output(self) -> u64 {
        match self.output {
            Some(value) => value,
            None => 0,
        }
    }

    pub(in crate::agents) const fn raw_fresh_input(self) -> Option<u64> {
        self.fresh_input
    }

    pub(in crate::agents) const fn raw_cache_write(self) -> Option<u64> {
        self.cache_write
    }

    pub(in crate::agents) const fn raw_cache_read(self) -> Option<u64> {
        self.cache_read
    }

    pub(in crate::agents) const fn raw_output(self) -> Option<u64> {
        self.output
    }

    pub(crate) const fn is_zero_input(self) -> bool {
        self.input_sum == 0
    }

    #[cfg(test)]
    pub(in crate::agents) const fn normalized_parts(self) -> (u64, u64, u64, u64) {
        (
            self.fresh_input(),
            self.cache_write(),
            self.cache_read(),
            self.output(),
        )
    }

    pub(in crate::agents) const fn same_call(self, other: Self) -> bool {
        self.fresh_input() == other.fresh_input()
            && self.cache_write() == other.cache_write()
            && self.cache_read() == other.cache_read()
            && self.output() == other.output()
    }

    pub(in crate::agents) const fn to_current_usage(self) -> AgentCurrentUsage {
        AgentCurrentUsage {
            input_tokens: self.fresh_input,
            output_tokens: self.output,
            cache_creation_input_tokens: self.cache_write,
            cache_read_input_tokens: self.cache_read,
        }
    }
}

fn normalize_percent(percent: f64) -> Option<f64> {
    if !percent.is_finite() {
        return None;
    }
    let clamped = percent.clamp(0.0, 100.0);
    Some(if clamped == 0.0 { 0.0 } else { clamped })
}

pub(in crate::agents) fn round_percent(percent: f64) -> u8 {
    percent.round().clamp(0.0, 100.0) as u8
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum OccupancyInner {
    Tokens(u64),
    Percent(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Occupancy(OccupancyInner);

impl Occupancy {
    pub(crate) const fn tokens(tokens: u64) -> Self {
        Self(OccupancyInner::Tokens(tokens))
    }

    pub(crate) fn percent(percent: f64) -> Option<Self> {
        normalize_percent(percent).map(|normalized| Self(OccupancyInner::Percent(normalized)))
    }

    pub(in crate::agents) const fn percent_u8(percent: u8) -> Self {
        let clamped = if percent > 100 { 100 } else { percent };
        Self(OccupancyInner::Percent(clamped as f64))
    }

    pub(in crate::agents) const fn as_tokens(self) -> Option<u64> {
        match self.0 {
            OccupancyInner::Tokens(tokens) => Some(tokens),
            OccupancyInner::Percent(_) => None,
        }
    }

    pub(in crate::agents) const fn as_percent(self) -> Option<f64> {
        match self.0 {
            OccupancyInner::Percent(percent) => Some(percent),
            OccupancyInner::Tokens(_) => None,
        }
    }

    pub(in crate::agents) fn rounded_percent(self) -> Option<u8> {
        self.as_percent().map(round_percent)
    }

    pub(in crate::agents) fn is_nonzero(self) -> bool {
        match self.0 {
            OccupancyInner::Tokens(tokens) => tokens > 0,
            OccupancyInner::Percent(percent) => percent > 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OccupancyMeasure {
    CallInput,
    ProviderFigure,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::agents) enum ReadingBasis {
    #[default]
    Measured,
    PostCompactionEstimate,
}

impl ReadingBasis {
    pub(in crate::agents) const fn is_measured(self) -> bool {
        matches!(self, Self::Measured)
    }

    pub(in crate::agents) const fn is_estimate(self) -> bool {
        matches!(self, Self::PostCompactionEstimate)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ReadingBody {
    Call(CallSplit),
    ProviderAndCall {
        occupancy: Occupancy,
        call: CallSplit,
    },
    OccupancyOnly {
        occupancy: Occupancy,
        measure: OccupancyMeasure,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingShapeMarker {
    Call,
    ProviderAndCall,
    OccupancyCallInput,
    OccupancyProviderFigure,
}

pub(in crate::agents) fn is_r8_zero_call(occupancy: Occupancy, call: CallSplit) -> bool {
    occupancy.is_nonzero() && call.is_zero_input()
}

pub(in crate::agents) fn strip_r8_zero_call(
    total_tokens: Option<u64>,
    call: Option<CallSplit>,
    reading_is_estimate: bool,
) -> (Option<CallSplit>, ReadingBasis) {
    let r8_zero_call = total_tokens
        .zip(call)
        .is_some_and(|(total, call)| is_r8_zero_call(Occupancy::tokens(total), call));
    let call = (!r8_zero_call).then_some(call).flatten();
    let basis = if reading_is_estimate {
        ReadingBasis::PostCompactionEstimate
    } else {
        ReadingBasis::Measured
    };
    (call, basis)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextReading {
    body: ReadingBody,
    companion_percent: Option<f64>,
    observed_at: Timestamp,
    basis: ReadingBasis,
}

impl ContextReading {
    pub(crate) const fn from_call(call: CallSplit, observed_at: Timestamp) -> Self {
        Self {
            body: ReadingBody::Call(call),
            companion_percent: None,
            observed_at,
            basis: ReadingBasis::Measured,
        }
    }

    pub(crate) fn provider_and_call(
        occupancy: Occupancy,
        call: CallSplit,
        observed_at: Timestamp,
    ) -> Self {
        if is_r8_zero_call(occupancy, call) {
            return Self::occupancy_only(occupancy, OccupancyMeasure::ProviderFigure, observed_at);
        }
        Self {
            body: ReadingBody::ProviderAndCall { occupancy, call },
            companion_percent: None,
            observed_at,
            basis: ReadingBasis::Measured,
        }
    }

    pub(crate) const fn occupancy_only(
        occupancy: Occupancy,
        measure: OccupancyMeasure,
        observed_at: Timestamp,
    ) -> Self {
        Self {
            body: ReadingBody::OccupancyOnly { occupancy, measure },
            companion_percent: None,
            observed_at,
            basis: ReadingBasis::Measured,
        }
    }

    pub(in crate::agents) const fn post_compaction_estimate(
        occupancy: Occupancy,
        observed_at: Timestamp,
    ) -> Self {
        Self {
            body: ReadingBody::OccupancyOnly {
                occupancy,
                measure: OccupancyMeasure::ProviderFigure,
            },
            companion_percent: None,
            observed_at,
            basis: ReadingBasis::PostCompactionEstimate,
        }
    }

    pub(in crate::agents) const fn occupancy_only_with_basis(
        occupancy: Occupancy,
        measure: OccupancyMeasure,
        observed_at: Timestamp,
        basis: ReadingBasis,
    ) -> Self {
        Self {
            body: ReadingBody::OccupancyOnly { occupancy, measure },
            companion_percent: None,
            observed_at,
            basis,
        }
    }

    pub(in crate::agents) fn with_companion_percent(mut self, percent: f64) -> Self {
        if self.occupancy_tokens().is_some() {
            self.companion_percent = normalize_percent(percent);
        }
        self
    }

    pub(in crate::agents) fn with_optional_companion_percent(self, percent: Option<f64>) -> Self {
        match percent {
            Some(percent) => self.with_companion_percent(percent),
            None => self,
        }
    }

    pub(in crate::agents) const fn companion_percent(self) -> Option<f64> {
        self.companion_percent
    }

    pub(crate) const fn body(self) -> ReadingBody {
        self.body
    }

    pub(in crate::agents) const fn occupancy(self) -> Occupancy {
        match self.body {
            ReadingBody::Call(call) => Occupancy::tokens(call.input_tokens()),
            ReadingBody::ProviderAndCall { occupancy, .. }
            | ReadingBody::OccupancyOnly { occupancy, .. } => occupancy,
        }
    }

    pub(crate) const fn occupancy_tokens(self) -> Option<u64> {
        self.occupancy().as_tokens()
    }

    pub(crate) const fn occupancy_percent(self) -> Option<f64> {
        self.occupancy().as_percent()
    }

    pub const fn call(self) -> Option<CallSplit> {
        match self.body {
            ReadingBody::Call(call) | ReadingBody::ProviderAndCall { call, .. } => Some(call),
            ReadingBody::OccupancyOnly { .. } => None,
        }
    }

    #[cfg(test)]
    pub(super) const fn measure(self) -> OccupancyMeasure {
        match self.body {
            ReadingBody::Call(_) => OccupancyMeasure::CallInput,
            ReadingBody::ProviderAndCall { .. } => OccupancyMeasure::ProviderFigure,
            ReadingBody::OccupancyOnly { measure, .. } => measure,
        }
    }

    pub(in crate::agents) const fn can_join_call(self) -> bool {
        matches!(
            self.body,
            ReadingBody::OccupancyOnly {
                measure: OccupancyMeasure::CallInput,
                ..
            }
        ) && self.basis.is_measured()
    }

    pub(in crate::agents) const fn observed_at(self) -> Timestamp {
        self.observed_at
    }

    pub(in crate::agents) const fn basis(self) -> ReadingBasis {
        self.basis
    }

    pub(crate) const fn is_measured(self) -> bool {
        self.basis.is_measured()
    }

    pub(in crate::agents) const fn is_estimate(self) -> bool {
        self.basis.is_estimate()
    }

    pub(crate) fn is_nonzero(self) -> bool {
        self.occupancy().is_nonzero()
    }

    pub(in crate::agents) const fn shape_marker(self) -> ReadingShapeMarker {
        match self.body {
            ReadingBody::Call(_) => ReadingShapeMarker::Call,
            ReadingBody::ProviderAndCall { .. } => ReadingShapeMarker::ProviderAndCall,
            ReadingBody::OccupancyOnly {
                measure: OccupancyMeasure::CallInput,
                ..
            } => ReadingShapeMarker::OccupancyCallInput,
            ReadingBody::OccupancyOnly {
                measure: OccupancyMeasure::ProviderFigure,
                ..
            } => ReadingShapeMarker::OccupancyProviderFigure,
        }
    }
}

pub(in crate::agents) fn decode_marked_reading(
    marker: ReadingShapeMarker,
    occupancy: Option<Occupancy>,
    call: Option<CallSplit>,
    companion_percent: Option<f64>,
    basis: ReadingBasis,
    observed_at: Timestamp,
) -> Option<ContextReading> {
    let reading = match marker {
        ReadingShapeMarker::Call => call.map(|call| ContextReading::from_call(call, observed_at)),
        ReadingShapeMarker::ProviderAndCall => match (occupancy, call) {
            (Some(occ), Some(call)) => {
                Some(ContextReading::provider_and_call(occ, call, observed_at))
            }
            (Some(occ), None) => Some(ContextReading::occupancy_only_with_basis(
                occ,
                OccupancyMeasure::ProviderFigure,
                observed_at,
                basis,
            )),
            (None, Some(call)) => Some(ContextReading::from_call(call, observed_at)),
            (None, None) => None,
        },
        ReadingShapeMarker::OccupancyCallInput => occupancy.map(|occ| {
            ContextReading::occupancy_only_with_basis(
                occ,
                OccupancyMeasure::CallInput,
                observed_at,
                basis,
            )
        }),
        ReadingShapeMarker::OccupancyProviderFigure => occupancy.map(|occ| {
            ContextReading::occupancy_only_with_basis(
                occ,
                OccupancyMeasure::ProviderFigure,
                observed_at,
                basis,
            )
        }),
    };
    reading.map(|reading| reading.with_optional_companion_percent(companion_percent))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ReadingUpdate {
    #[default]
    Keep,
    ClearAt(Timestamp),
    Replace(ContextReading),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadingUpdateOutcome {
    Applied,
    Unchanged,
    Rejected,
}

impl ReadingUpdate {
    pub(super) fn apply(
        self,
        target: &mut Option<ContextReading>,
        fence: &mut Option<Timestamp>,
    ) -> ReadingUpdateOutcome {
        let effective_fence = match (target.map(ContextReading::observed_at), *fence) {
            (Some(target_at), Some(fence_at)) => Some(target_at.max(fence_at)),
            (Some(at), None) | (None, Some(at)) => Some(at),
            (None, None) => None,
        };
        match self {
            Self::Keep => ReadingUpdateOutcome::Unchanged,
            Self::ClearAt(observed_at) => {
                if effective_fence.is_some_and(|at| observed_at < at) {
                    return ReadingUpdateOutcome::Rejected;
                }
                let had_reading = target.take().is_some();
                let advanced_fence = fence.is_none_or(|at| observed_at > at);
                if advanced_fence {
                    *fence = Some(observed_at);
                }
                if had_reading || advanced_fence {
                    ReadingUpdateOutcome::Applied
                } else {
                    ReadingUpdateOutcome::Unchanged
                }
            }
            Self::Replace(incoming) => {
                let incoming_at = incoming.observed_at();
                if effective_fence.is_some_and(|at| incoming_at < at) {
                    return ReadingUpdateOutcome::Rejected;
                }
                let advanced_fence = fence.is_none_or(|at| incoming_at > at);
                if advanced_fence {
                    *fence = Some(incoming_at);
                }
                if *target == Some(incoming) && !advanced_fence {
                    return ReadingUpdateOutcome::Unchanged;
                }
                *target = Some(incoming);
                ReadingUpdateOutcome::Applied
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DecodedReading {
    pub(crate) reading: Option<ContextReading>,
    pub(crate) unpaired_call: Option<CallSplit>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RetiredReading {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) occupancy_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::agents) occupancy_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::agents) call: Option<AgentCurrentUsage>,
}

impl RetiredReading {
    pub(crate) fn from_reading(reading: ContextReading) -> Option<Self> {
        if reading.is_estimate() || !reading.is_nonzero() {
            return None;
        }
        let retired = Self {
            occupancy_tokens: reading.occupancy_tokens().filter(|tokens| *tokens > 0),
            occupancy_pct: reading.occupancy_percent().filter(|pct| *pct > 0.0),
            call: reading
                .call()
                .filter(|call| !call.is_zero_input())
                .map(CallSplit::to_current_usage),
        };
        (!retired.is_empty()).then_some(retired)
    }

    pub(crate) fn from_decoded(decoded: DecodedReading) -> Option<Self> {
        let mut retired = Self::from_reading(decoded.reading?)?;
        if retired.call.is_none() {
            retired.call = decoded
                .unpaired_call
                .filter(|call| !call.is_zero_input())
                .map(CallSplit::to_current_usage);
        }
        Some(retired)
    }

    pub(crate) fn from_occupancy_tokens(tokens: u64) -> Option<Self> {
        (tokens > 0).then_some(Self {
            occupancy_tokens: Some(tokens),
            occupancy_pct: None,
            call: None,
        })
    }

    const fn is_empty(&self) -> bool {
        self.occupancy_tokens.is_none() && self.occupancy_pct.is_none() && self.call.is_none()
    }

    fn call_split(&self) -> Option<CallSplit> {
        self.call.as_ref().and_then(CallSplit::from_current_usage)
    }

    fn retires_occupancy(&self, occupancy: Occupancy) -> bool {
        occupancy
            .as_tokens()
            .zip(self.occupancy_tokens)
            .is_some_and(|(actual, retired)| actual == retired)
            || occupancy
                .as_percent()
                .zip(self.occupancy_pct)
                .is_some_and(|(actual, retired)| actual == retired)
    }

    fn retires_call(&self, call: CallSplit) -> bool {
        self.call_split()
            .is_some_and(|retired| retired.same_call(call))
    }

    fn same_entry(&self, other: &Self) -> bool {
        self.occupancy_tokens == other.occupancy_tokens
            && self.occupancy_pct == other.occupancy_pct
            && match (self.call_split(), other.call_split()) {
                (Some(a), Some(b)) => a.same_call(b),
                (None, None) => true,
                _ => false,
            }
    }

    fn filter_reading(&self, reading: ContextReading) -> Option<ContextReading> {
        match reading.body() {
            ReadingBody::OccupancyOnly { occupancy, .. } => {
                (!self.retires_occupancy(occupancy)).then_some(reading)
            }
            ReadingBody::Call(call) => (!(self.retires_call(call)
                || self.retires_occupancy(Occupancy::tokens(call.input_tokens()))))
            .then_some(reading),
            ReadingBody::ProviderAndCall { occupancy, call } => {
                if self.retires_occupancy(occupancy) {
                    return None;
                }
                if self.retires_call(call) {
                    return Some(
                        ContextReading::occupancy_only_with_basis(
                            occupancy,
                            OccupancyMeasure::ProviderFigure,
                            reading.observed_at(),
                            reading.basis(),
                        )
                        .with_optional_companion_percent(reading.companion_percent()),
                    );
                }
                Some(reading)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RetiredReadings {
    entries: [Option<RetiredReading>; 2],
}

impl RetiredReadings {
    pub(in crate::agents) fn is_empty(&self) -> bool {
        self.entries[0].is_none()
    }

    pub(in crate::agents) fn from_one(entry: RetiredReading) -> Self {
        let mut out = Self::default();
        out.push(entry);
        out
    }

    pub(crate) fn from_pair(first: Option<RetiredReading>, second: Option<RetiredReading>) -> Self {
        let mut out = Self::default();
        if let Some(entry) = first {
            out.push(entry);
        }
        if let Some(entry) = second {
            out.push(entry);
        }
        out
    }

    fn push(&mut self, entry: RetiredReading) {
        if entry.is_empty() || self.iter().any(|existing| existing.same_entry(&entry)) {
            return;
        }
        if self.entries[0].is_none() {
            self.entries[0] = Some(entry);
        } else if self.entries[1].is_none() {
            self.entries[1] = Some(entry);
        }
    }

    fn iter(&self) -> impl Iterator<Item = RetiredReading> + '_ {
        self.entries.into_iter().flatten()
    }

    pub(crate) fn first_occupancy_tokens(&self) -> Option<u64> {
        self.iter().find_map(|entry| entry.occupancy_tokens)
    }

    pub(crate) fn filter_reading(&self, mut reading: ContextReading) -> Option<ContextReading> {
        for entry in self.iter() {
            reading = entry.filter_reading(reading)?;
        }
        Some(reading)
    }

    pub(in crate::agents) fn retires_call(&self, call: CallSplit) -> bool {
        self.iter().any(|entry| entry.retires_call(call))
    }
}

impl Serialize for RetiredReadings {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;

        let len = self.iter().count();
        let mut seq = serializer.serialize_seq(Some(len))?;
        for entry in self.iter() {
            seq.serialize_element(&entry)?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for RetiredReadings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Vec::<RetiredReading>::deserialize(deserializer)?;
        let mut out = Self::default();
        for entry in raw {
            out.push(entry);
        }
        Ok(out)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReadingRail {
    Sidecar,
    #[default]
    Durable,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct JoinedContextReading {
    occupancy: Occupancy,
    companion_percent: Option<f64>,
    call: Option<CallSplit>,
    basis: ReadingBasis,
    rail: ReadingRail,
}

impl JoinedContextReading {
    fn from_reading(reading: ContextReading, call: Option<CallSplit>, rail: ReadingRail) -> Self {
        Self {
            occupancy: reading.occupancy(),
            companion_percent: reading.companion_percent(),
            call,
            basis: reading.basis(),
            rail,
        }
    }

    const fn rail(self) -> ReadingRail {
        self.rail
    }

    const fn companion_percent(self) -> Option<f64> {
        self.companion_percent
    }

    pub(crate) const fn is_sidecar(self) -> bool {
        matches!(self.rail, ReadingRail::Sidecar)
    }

    pub(crate) const fn occupancy_tokens(self) -> Option<u64> {
        self.occupancy.as_tokens()
    }

    pub(in crate::agents) const fn occupancy_percent(self) -> Option<f64> {
        self.occupancy.as_percent()
    }

    pub(crate) const fn call(self) -> Option<CallSplit> {
        self.call
    }

    pub(in crate::agents) const fn basis(self) -> ReadingBasis {
        self.basis
    }

    pub(crate) const fn is_measured(self) -> bool {
        self.basis.is_measured()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextFill {
    basis: ReadingBasis,
    tokens: Option<u64>,
    window: Option<u64>,
    exact_percent: Option<f64>,
    display_percent: Option<u8>,
    precise: bool,
    call: Option<CallSplit>,
}

pub(in crate::agents) fn positive_window(window: Option<u64>) -> Option<u64> {
    window.filter(|window| *window > 0)
}

fn tokens_percent(tokens: u64, window: u64) -> (f64, u8) {
    let exact = (tokens as f64 / window as f64 * 100.0).clamp(0.0, 100.0);
    let display = ((u128::from(tokens) * 100) / u128::from(window)).min(100) as u8;
    (exact, display)
}

fn floor_percent(percent: f64) -> u8 {
    percent.clamp(0.0, 100.0).floor() as u8
}

impl ContextFill {
    fn from_token_occupancy(
        basis: ReadingBasis,
        tokens: u64,
        window: Option<u64>,
        companion_percent: Option<f64>,
        call: Option<CallSplit>,
    ) -> Self {
        let window = positive_window(window);
        let (exact_percent, display_percent, precise) = match window {
            Some(window) => {
                let (exact, display) = tokens_percent(tokens, window);
                (Some(exact), Some(display), true)
            }
            None => match companion_percent.and_then(normalize_percent) {
                Some(exact) => (
                    Some(exact),
                    Some(floor_percent(exact)),
                    exact.fract() != 0.0,
                ),
                None => (None, None, false),
            },
        };
        Self {
            basis,
            tokens: Some(tokens),
            window,
            exact_percent,
            display_percent,
            precise,
            call,
        }
    }

    fn from_percent_occupancy(
        basis: ReadingBasis,
        percent: Option<f64>,
        window: Option<u64>,
        call: Option<CallSplit>,
    ) -> Self {
        let exact = percent.and_then(normalize_percent);
        Self {
            basis,
            tokens: None,
            window: positive_window(window),
            exact_percent: exact,
            display_percent: exact.map(floor_percent),
            precise: exact.is_some_and(|pct| pct.fract() != 0.0),
            call,
        }
    }

    pub(crate) fn from_joined(
        reading: JoinedContextReading,
        sidecar_window: Option<u64>,
        durable_window: Option<u64>,
        default_window: Option<u64>,
    ) -> Option<Self> {
        if let Some(tokens) = reading.occupancy_tokens() {
            let window = positive_window(sidecar_window)
                .or_else(|| positive_window(durable_window))
                .or_else(|| positive_window(default_window));
            return Some(Self::from_token_occupancy(
                reading.basis(),
                tokens,
                window,
                reading.companion_percent(),
                reading.call(),
            ));
        }
        let pct = reading.occupancy_percent().and_then(normalize_percent)?;
        let window = match reading.rail() {
            ReadingRail::Sidecar => positive_window(sidecar_window),
            ReadingRail::Durable => positive_window(durable_window),
        };
        Some(Self::from_percent_occupancy(
            reading.basis(),
            Some(pct),
            window,
            reading.call(),
        ))
    }

    pub(crate) fn from_reading(reading: ContextReading, window: Option<u64>) -> Self {
        if let Some(tokens) = reading.occupancy_tokens() {
            return Self::from_token_occupancy(
                reading.basis(),
                tokens,
                window,
                reading.companion_percent(),
                reading.call(),
            );
        }
        Self::from_percent_occupancy(
            reading.basis(),
            reading.occupancy_percent(),
            window,
            reading.call(),
        )
    }

    pub(crate) fn from_tokens(tokens: u64, window: Option<u64>) -> Self {
        Self::from_token_occupancy(ReadingBasis::Measured, tokens, window, None, None)
    }

    pub(crate) fn rebased(self, target_window: u64) -> Option<Self> {
        if target_window == 0 {
            return None;
        }
        if let Some(tokens) = self.tokens {
            let (exact, display) = tokens_percent(tokens, target_window);
            return Some(Self {
                window: Some(target_window),
                exact_percent: Some(exact),
                display_percent: Some(display),
                precise: true,
                ..self
            });
        }
        let source_window = self.window?;
        let exact =
            (self.exact_percent? * source_window as f64 / target_window as f64).clamp(0.0, 100.0);
        let exact = if exact == 0.0 { 0.0 } else { exact };
        Some(Self {
            window: Some(target_window),
            exact_percent: Some(exact),
            display_percent: Some(floor_percent(exact)),
            ..self
        })
    }

    #[cfg(test)]
    pub(in crate::agents) const fn basis(self) -> ReadingBasis {
        self.basis
    }

    pub const fn is_measured(self) -> bool {
        self.basis.is_measured()
    }

    #[cfg(test)]
    pub(crate) const fn is_estimate(self) -> bool {
        self.basis.is_estimate()
    }

    pub const fn tokens(self) -> Option<u64> {
        self.tokens
    }

    pub(crate) const fn window(self) -> Option<u64> {
        self.window
    }

    pub const fn exact_percent(self) -> Option<f64> {
        self.exact_percent
    }

    pub const fn display_percent(self) -> Option<u8> {
        self.display_percent
    }

    pub(crate) const fn precise_percent(self) -> Option<f64> {
        if self.basis.is_measured() && self.precise {
            self.exact_percent
        } else {
            None
        }
    }

    pub(crate) const fn estimated_percent(self) -> Option<f64> {
        if self.basis.is_estimate() {
            self.exact_percent
        } else {
            None
        }
    }

    pub(crate) const fn call(self) -> Option<CallSplit> {
        self.call
    }

    pub(crate) fn is_nonzero(self) -> bool {
        self.tokens.is_some_and(|tokens| tokens > 0)
            || self.exact_percent.is_some_and(|percent| percent > 0.0)
    }
}

pub(in crate::agents) fn filter_sidecar_decoded(
    decoded: DecodedReading,
    retired: RetiredReadings,
    compacted_unmeasured: bool,
) -> DecodedReading {
    let reading = decoded.reading.and_then(|reading| {
        let reading = retired.filter_reading(reading)?;
        if compacted_unmeasured
            && reading.is_measured()
            && reading.occupancy_tokens().is_none_or(|tokens| tokens == 0)
        {
            return None;
        }
        if reading.is_estimate() && !reading.is_nonzero() {
            return None;
        }
        Some(reading)
    });
    let unpaired_call = reading.and_then(|_| {
        decoded
            .unpaired_call
            .filter(|call| !retired.retires_call(*call))
    });
    DecodedReading {
        reading,
        unpaired_call,
    }
}

pub(crate) fn join_context_readings(
    sidecar: Option<&super::AgentContext>,
    usage: &crate::agents::AgentUsageSummary,
    retired: RetiredReadings,
    compacted_unmeasured: bool,
) -> Option<JoinedContextReading> {
    let s_decoded = sidecar
        .and_then(|context| {
            let tokens = context.tokens.as_ref()?;
            Some(filter_sidecar_decoded(
                tokens.decode_reading(context.observed_at),
                retired,
                compacted_unmeasured,
            ))
        })
        .unwrap_or_default();
    let s_measured = s_decoded.reading.filter(|reading| reading.is_measured());
    let s_estimate = s_decoded
        .reading
        .filter(|reading| reading.is_estimate())
        .or_else(|| {
            compacted_unmeasured
                .then(|| sidecar?.post_compaction_estimate_reading())
                .flatten()
        })
        .filter(|reading| reading.is_nonzero());

    let d_raw = usage
        .decode_reading(Timestamp::UNIX_EPOCH)
        .reading
        .and_then(|reading| retired.filter_reading(reading))
        .and_then(|reading| {
            if compacted_unmeasured {
                if !reading.is_nonzero() {
                    return None;
                }
                if reading.occupancy_percent().is_some()
                    && positive_window(usage.context_window).is_none()
                {
                    return None;
                }
                if reading.is_measured() && reading.call().is_none() {
                    return Some(
                        ContextReading::post_compaction_estimate(
                            reading.occupancy(),
                            reading.observed_at(),
                        )
                        .with_optional_companion_percent(reading.companion_percent()),
                    );
                }
            }
            if reading.is_estimate() && !reading.is_nonzero() {
                return None;
            }
            Some(reading)
        });
    let d_measured = d_raw.filter(|reading| reading.is_measured());
    let d_estimate = d_raw.filter(|reading| reading.is_estimate());

    if let Some(s) = s_measured {
        let call = if s.can_join_call() {
            let target_tokens = s.occupancy_tokens();
            let matching = |candidate: CallSplit| target_tokens == Some(candidate.input_tokens());
            s_decoded
                .unpaired_call
                .filter(|call| matching(*call))
                .or_else(|| {
                    d_measured
                        .and_then(ContextReading::call)
                        .filter(|call| matching(*call))
                })
        } else {
            s.call()
        };
        return Some(JoinedContextReading::from_reading(
            s,
            call,
            ReadingRail::Sidecar,
        ));
    }
    if let Some(d) = d_measured {
        return Some(JoinedContextReading::from_reading(
            d,
            d.call(),
            ReadingRail::Durable,
        ));
    }
    if let Some(d) = d_estimate {
        return Some(JoinedContextReading::from_reading(
            d,
            None,
            ReadingRail::Durable,
        ));
    }
    s_estimate.map(|s| JoinedContextReading::from_reading(s, None, ReadingRail::Sidecar))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadingChannel {
    Push,
    HookObserved,
    Mod,
    Local,
    Lifecycle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::agents) enum ChannelReadingShape {
    None,
    Call,
    ProviderAndCall {
        occupancy_only_measure: OccupancyMeasure,
    },
    OccupancyOnly(OccupancyMeasure),
    PluginWire,
}

impl ChannelReadingShape {
    pub(in crate::agents) const fn reports_tokens(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::agents) enum ContextReadingShape {
    None,
    Uniform(ChannelReadingShape),
    PerChannel {
        push: ChannelReadingShape,
        hook_observed: ChannelReadingShape,
        mod_report: ChannelReadingShape,
        local: ChannelReadingShape,
        lifecycle: ChannelReadingShape,
    },
}

impl ContextReadingShape {
    pub(in crate::agents) const fn for_channel(
        self,
        channel: ReadingChannel,
    ) -> ChannelReadingShape {
        match self {
            Self::None => ChannelReadingShape::None,
            Self::Uniform(shape) => shape,
            Self::PerChannel {
                push,
                hook_observed,
                mod_report,
                local,
                lifecycle,
            } => match channel {
                ReadingChannel::Push => push,
                ReadingChannel::HookObserved => hook_observed,
                ReadingChannel::Mod => mod_report,
                ReadingChannel::Local => local,
                ReadingChannel::Lifecycle => lifecycle,
            },
        }
    }

    pub(in crate::agents) const fn reports_tokens(self) -> bool {
        match self {
            Self::None => false,
            Self::Uniform(shape) => shape.reports_tokens(),
            Self::PerChannel {
                push,
                hook_observed,
                mod_report,
                local,
                lifecycle,
            } => {
                push.reports_tokens()
                    || hook_observed.reports_tokens()
                    || mod_report.reports_tokens()
                    || local.reports_tokens()
                    || lifecycle.reports_tokens()
            }
        }
    }

    pub(in crate::agents) const fn is_valid(self) -> bool {
        match self {
            Self::None => true,
            Self::Uniform(shape) => shape.reports_tokens(),
            Self::PerChannel { .. } => self.reports_tokens(),
        }
    }
}

#[derive(Clone, Copy)]
enum CallPrecedence {
    ScalarFirst,
    CallFirst,
}

struct ShimInput {
    shape: ChannelReadingShape,
    call_precedence: CallPrecedence,
    allow_call_bare_total: bool,
    tokens: Option<u64>,
    call: Option<CallSplit>,
    percent: Option<f64>,
    window: Option<u64>,
    basis: ReadingBasis,
    observed_at: Timestamp,
}

fn shim_reading(input: ShimInput) -> Option<ContextReading> {
    let pct = input.percent.and_then(Occupancy::percent);
    let occ = input.tokens.map(Occupancy::tokens).or(pct);
    let reading = match input.shape {
        ChannelReadingShape::None => None,
        ChannelReadingShape::Call => {
            let scalar = input
                .allow_call_bare_total
                .then_some(input.tokens)
                .flatten()
                .map(|tokens| {
                    ContextReading::occupancy_only_with_basis(
                        Occupancy::tokens(tokens),
                        OccupancyMeasure::ProviderFigure,
                        input.observed_at,
                        input.basis,
                    )
                });
            let call = input
                .call
                .map(|call| ContextReading::from_call(call, input.observed_at));
            match input.call_precedence {
                CallPrecedence::ScalarFirst => scalar.or(call),
                CallPrecedence::CallFirst => call.or(scalar),
            }
            .or_else(|| {
                pct.map(|pct| {
                    ContextReading::occupancy_only_with_basis(
                        pct,
                        OccupancyMeasure::ProviderFigure,
                        input.observed_at,
                        input.basis,
                    )
                })
            })
        }
        ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure,
        } => match (occ, input.call) {
            (Some(occ), Some(call)) => Some(ContextReading::provider_and_call(
                occ,
                call,
                input.observed_at,
            )),
            (Some(occ), None) => Some(ContextReading::occupancy_only_with_basis(
                occ,
                occupancy_only_measure,
                input.observed_at,
                input.basis,
            )),
            (None, Some(call)) => Some(ContextReading::from_call(call, input.observed_at)),
            (None, None) => None,
        },
        ChannelReadingShape::OccupancyOnly(measure) => occ.map(|occ| {
            ContextReading::occupancy_only_with_basis(occ, measure, input.observed_at, input.basis)
        }),
        ChannelReadingShape::PluginWire => match (input.tokens, input.call, pct) {
            (Some(tokens), Some(call), _) => Some(ContextReading::provider_and_call(
                Occupancy::tokens(tokens),
                call,
                input.observed_at,
            )),
            (None, Some(call), _) => Some(ContextReading::from_call(call, input.observed_at)),
            (Some(tokens), None, _) => Some(ContextReading::occupancy_only_with_basis(
                Occupancy::tokens(tokens),
                OccupancyMeasure::CallInput,
                input.observed_at,
                input.basis,
            )),
            (None, None, Some(pct)) => Some(ContextReading::occupancy_only_with_basis(
                pct,
                OccupancyMeasure::ProviderFigure,
                input.observed_at,
                input.basis,
            )),
            (None, None, None) => None,
        },
    };
    let companion_percent = positive_window(input.window)
        .is_none()
        .then_some(input.percent)
        .flatten();
    reading.map(|reading| reading.with_optional_companion_percent(companion_percent))
}

pub(super) fn legacy_reading_shim(
    kind: &str,
    channel: ReadingChannel,
    tokens: &AgentTokenUsage,
    observed_at: Timestamp,
) -> Option<ContextReading> {
    let observed_at = tokens.reading_observed_at.unwrap_or(observed_at);
    if tokens.reading_shape.is_some() {
        return tokens.decode_reading(observed_at).reading;
    }
    let Some(spec) = crate::agents::spec_by_kind(kind) else {
        return tokens.decode_reading(observed_at).reading;
    };
    let shape = spec.capabilities.context_reading.for_channel(channel);
    let call = tokens
        .current_usage
        .as_ref()
        .and_then(CallSplit::from_current_usage);
    let percent = tokens
        .used_percentage_exact
        .and_then(normalize_percent)
        .or_else(|| tokens.used_percentage.map(|pct| f64::from(pct.min(100))));
    let basis = if tokens.reading_is_estimate {
        ReadingBasis::PostCompactionEstimate
    } else {
        ReadingBasis::Measured
    };
    shim_reading(ShimInput {
        shape,
        call_precedence: CallPrecedence::ScalarFirst,
        allow_call_bare_total: true,
        tokens: tokens.current_context_tokens,
        call,
        percent,
        window: tokens.context_window_size,
        basis,
        observed_at,
    })
}

pub(super) fn normalize_tokens_with_shim(
    kind: &str,
    channel: ReadingChannel,
    tokens: &mut AgentTokenUsage,
    observed_at: Timestamp,
) -> Option<ContextReading> {
    if tokens.reading_shape.is_some() {
        let at = *tokens.reading_observed_at.get_or_insert(observed_at);
        return tokens.decode_reading(at).reading;
    }
    if tokens.explicit_clear_at().is_some() {
        return None;
    }
    let reading = legacy_reading_shim(kind, channel, tokens, observed_at);
    let legacy_pct = tokens.used_percentage;
    tokens.clear_reading();
    if let Some(reading) = reading {
        tokens.write_reading_with_legacy_percentage(reading, legacy_pct);
    }
    reading
}

fn shim_usage_with_policy(
    kind: &str,
    channel: ReadingChannel,
    usage: &crate::agents::AgentUsageSummary,
    observed_at: Timestamp,
    allow_call_bare_total: bool,
) -> Option<ContextReading> {
    if usage.is_reading_cleared() {
        return None;
    }
    if usage.reading_shape.is_some() {
        return usage.decode_reading(observed_at).reading;
    }
    let Some(spec) = crate::agents::spec_by_kind(kind) else {
        return usage.decode_reading(observed_at).reading;
    };
    let shape = spec.capabilities.context_reading.for_channel(channel);
    let (call, basis) = strip_r8_zero_call(
        usage.total_tokens,
        usage.raw_call_split(),
        usage.reading_is_estimate,
    );
    let percent = usage
        .context_pct_exact
        .and_then(normalize_percent)
        .or_else(|| usage.context_pct.map(|pct| f64::from(pct.min(100))));
    shim_reading(ShimInput {
        shape,
        call_precedence: CallPrecedence::CallFirst,
        allow_call_bare_total,
        tokens: usage.total_tokens,
        call,
        percent,
        window: usage.context_window,
        basis,
        observed_at,
    })
}

#[cfg(test)]
pub(super) fn legacy_usage_shim(
    kind: &str,
    channel: ReadingChannel,
    usage: &crate::agents::AgentUsageSummary,
    observed_at: Timestamp,
) -> Option<ContextReading> {
    shim_usage_with_policy(kind, channel, usage, observed_at, true)
}

fn normalize_usage_with_policy(
    kind: &str,
    channel: ReadingChannel,
    usage: &mut crate::agents::AgentUsageSummary,
    allow_call_bare_total: bool,
) -> Option<ContextReading> {
    if usage.is_reading_cleared() {
        return None;
    }
    if usage.reading_shape.is_some() {
        return usage.decode_reading(Timestamp::UNIX_EPOCH).reading;
    }
    let reading = shim_usage_with_policy(
        kind,
        channel,
        usage,
        Timestamp::UNIX_EPOCH,
        allow_call_bare_total,
    );
    let legacy_total = usage.total_tokens;
    let legacy_pct = usage.context_pct;
    usage.clear_reading();
    if let Some(reading) = reading {
        usage.write_reading_with_legacy(reading, legacy_total, legacy_pct);
    }
    reading
}

pub(crate) fn normalize_usage_with_shim(
    kind: &str,
    channel: ReadingChannel,
    usage: &mut crate::agents::AgentUsageSummary,
) -> Option<ContextReading> {
    normalize_usage_with_policy(kind, channel, usage, true)
}

pub(crate) fn normalize_child_usage_with_shim(
    kind: &str,
    channel: ReadingChannel,
    usage: &mut crate::agents::AgentUsageSummary,
) -> Option<ContextReading> {
    normalize_usage_with_policy(kind, channel, usage, false)
}
