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
    pub fn new(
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

    pub fn from_current_usage(usage: &AgentCurrentUsage) -> Option<Self> {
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

    pub const fn fresh_input(self) -> u64 {
        match self.fresh_input {
            Some(value) => value,
            None => 0,
        }
    }

    pub const fn cache_write(self) -> u64 {
        match self.cache_write {
            Some(value) => value,
            None => 0,
        }
    }

    pub const fn cache_read(self) -> u64 {
        match self.cache_read {
            Some(value) => value,
            None => 0,
        }
    }

    pub const fn output(self) -> u64 {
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

    pub const fn is_zero_input(self) -> bool {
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

    pub const fn to_current_usage(self) -> AgentCurrentUsage {
        AgentCurrentUsage {
            input_tokens: self.fresh_input,
            output_tokens: self.output,
            cache_creation_input_tokens: self.cache_write,
            cache_read_input_tokens: self.cache_read,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum OccupancyInner {
    Tokens(u64),
    Percent(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Occupancy(OccupancyInner);

impl Occupancy {
    pub const fn tokens(tokens: u64) -> Self {
        Self(OccupancyInner::Tokens(tokens))
    }

    pub fn percent(percent: f64) -> Option<Self> {
        if !percent.is_finite() {
            return None;
        }
        let clamped = percent.clamp(0.0, 100.0);
        let normalized = if clamped == 0.0 { 0.0 } else { clamped };
        Some(Self(OccupancyInner::Percent(normalized)))
    }

    pub const fn percent_u8(percent: u8) -> Self {
        let clamped = if percent > 100 { 100 } else { percent };
        Self(OccupancyInner::Percent(clamped as f64))
    }

    pub const fn as_tokens(self) -> Option<u64> {
        match self.0 {
            OccupancyInner::Tokens(tokens) => Some(tokens),
            OccupancyInner::Percent(_) => None,
        }
    }

    pub const fn as_percent(self) -> Option<f64> {
        match self.0 {
            OccupancyInner::Percent(percent) => Some(percent),
            OccupancyInner::Tokens(_) => None,
        }
    }

    pub(in crate::agents) fn rounded_percent(self) -> Option<u8> {
        self.as_percent()
            .map(|percent| percent.round().clamp(0.0, 100.0) as u8)
    }

    pub fn is_nonzero(self) -> bool {
        match self.0 {
            OccupancyInner::Tokens(tokens) => tokens > 0,
            OccupancyInner::Percent(percent) => percent > 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OccupancyMeasure {
    CallInput,
    ProviderFigure,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingBasis {
    #[default]
    Measured,
    PostCompactionEstimate,
}

impl ReadingBasis {
    pub const fn is_measured(self) -> bool {
        matches!(self, Self::Measured)
    }

    pub const fn is_estimate(self) -> bool {
        matches!(self, Self::PostCompactionEstimate)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReadingBody {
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextReading {
    body: ReadingBody,
    observed_at: Timestamp,
    basis: ReadingBasis,
}

impl ContextReading {
    pub const fn from_call(call: CallSplit, observed_at: Timestamp) -> Self {
        Self {
            body: ReadingBody::Call(call),
            observed_at,
            basis: ReadingBasis::Measured,
        }
    }

    pub fn provider_and_call(
        occupancy: Occupancy,
        call: CallSplit,
        observed_at: Timestamp,
    ) -> Self {
        if occupancy.is_nonzero() && call.is_zero_input() {
            return Self::occupancy_only(occupancy, OccupancyMeasure::ProviderFigure, observed_at);
        }
        Self {
            body: ReadingBody::ProviderAndCall { occupancy, call },
            observed_at,
            basis: ReadingBasis::Measured,
        }
    }

    pub const fn occupancy_only(
        occupancy: Occupancy,
        measure: OccupancyMeasure,
        observed_at: Timestamp,
    ) -> Self {
        Self {
            body: ReadingBody::OccupancyOnly { occupancy, measure },
            observed_at,
            basis: ReadingBasis::Measured,
        }
    }

    pub const fn post_compaction_estimate(occupancy: Occupancy, observed_at: Timestamp) -> Self {
        Self {
            body: ReadingBody::OccupancyOnly {
                occupancy,
                measure: OccupancyMeasure::ProviderFigure,
            },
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
            observed_at,
            basis,
        }
    }

    pub const fn body(self) -> ReadingBody {
        self.body
    }

    pub const fn occupancy(self) -> Occupancy {
        match self.body {
            ReadingBody::Call(call) => Occupancy::tokens(call.input_tokens()),
            ReadingBody::ProviderAndCall { occupancy, .. }
            | ReadingBody::OccupancyOnly { occupancy, .. } => occupancy,
        }
    }

    pub const fn occupancy_tokens(self) -> Option<u64> {
        self.occupancy().as_tokens()
    }

    pub const fn occupancy_percent(self) -> Option<f64> {
        self.occupancy().as_percent()
    }

    pub const fn call(self) -> Option<CallSplit> {
        match self.body {
            ReadingBody::Call(call) | ReadingBody::ProviderAndCall { call, .. } => Some(call),
            ReadingBody::OccupancyOnly { .. } => None,
        }
    }

    pub const fn measure(self) -> OccupancyMeasure {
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

    pub const fn observed_at(self) -> Timestamp {
        self.observed_at
    }

    pub const fn basis(self) -> ReadingBasis {
        self.basis
    }

    pub const fn is_measured(self) -> bool {
        self.basis.is_measured()
    }

    pub const fn is_estimate(self) -> bool {
        self.basis.is_estimate()
    }

    pub(in crate::agents) fn is_older_than(self, other: Self) -> bool {
        self.observed_at < other.observed_at
    }

    pub fn is_nonzero(self) -> bool {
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

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ReadingUpdate {
    #[default]
    Keep,
    Clear,
    Replace(ContextReading),
}

impl ReadingUpdate {
    pub fn apply(self, target: &mut Option<ContextReading>) -> bool {
        match self {
            Self::Keep => false,
            Self::Clear => target.take().is_some(),
            Self::Replace(incoming) => {
                if target.is_some_and(|stored| incoming.is_older_than(stored)) {
                    return false;
                }
                if *target == Some(incoming) {
                    return false;
                }
                *target = Some(incoming);
                true
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DecodedReading {
    pub reading: Option<ContextReading>,
    pub unpaired_call: Option<CallSplit>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RetiredReading {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupancy_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occupancy_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<AgentCurrentUsage>,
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

    pub(crate) const fn is_empty(&self) -> bool {
        self.occupancy_tokens.is_none() && self.occupancy_pct.is_none() && self.call.is_none()
    }

    pub(crate) fn call_split(&self) -> Option<CallSplit> {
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

    pub(crate) fn filter_reading(&self, reading: ContextReading) -> Option<ContextReading> {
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
                    return Some(ContextReading::occupancy_only_with_basis(
                        occupancy,
                        OccupancyMeasure::ProviderFigure,
                        reading.observed_at(),
                        reading.basis(),
                    ));
                }
                Some(reading)
            }
        }
    }

    pub(crate) fn enrich_call_from(mut self, other: Self) -> Self {
        if self.call.is_none() {
            self.call = other.call;
        }
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ReadingRail {
    Sidecar,
    #[default]
    Durable,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JoinedContextReading {
    occupancy_tokens: Option<u64>,
    occupancy_pct: Option<f64>,
    call: Option<AgentCurrentUsage>,
    is_estimate: bool,
    rail: ReadingRail,
}

impl JoinedContextReading {
    fn from_reading(reading: ContextReading, call: Option<CallSplit>, rail: ReadingRail) -> Self {
        Self {
            occupancy_tokens: reading.occupancy_tokens(),
            occupancy_pct: reading.occupancy_percent(),
            call: call.map(CallSplit::to_current_usage),
            is_estimate: reading.is_estimate(),
            rail,
        }
    }

    const fn rail(self) -> ReadingRail {
        self.rail
    }

    pub(crate) const fn is_sidecar(self) -> bool {
        matches!(self.rail, ReadingRail::Sidecar)
    }

    pub fn occupancy(self) -> Option<Occupancy> {
        self.occupancy_tokens
            .map(Occupancy::tokens)
            .or_else(|| self.occupancy_pct.and_then(Occupancy::percent))
    }

    pub const fn occupancy_tokens(self) -> Option<u64> {
        self.occupancy_tokens
    }

    pub const fn occupancy_percent(self) -> Option<f64> {
        self.occupancy_pct
    }

    pub fn call(self) -> Option<CallSplit> {
        self.call.as_ref().and_then(CallSplit::from_current_usage)
    }

    pub const fn basis(self) -> ReadingBasis {
        if self.is_estimate {
            ReadingBasis::PostCompactionEstimate
        } else {
            ReadingBasis::Measured
        }
    }

    pub const fn is_measured(self) -> bool {
        !self.is_estimate
    }

    pub const fn is_estimate(self) -> bool {
        self.is_estimate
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

fn positive_window(window: Option<u64>) -> Option<u64> {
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
    pub(crate) fn from_joined(
        reading: JoinedContextReading,
        sidecar_window: Option<u64>,
        durable_window: Option<u64>,
        default_window: Option<u64>,
    ) -> Option<Self> {
        let basis = reading.basis();
        let call = reading.call();
        if let Some(tokens) = reading.occupancy_tokens() {
            let window = positive_window(sidecar_window)
                .or_else(|| positive_window(durable_window))
                .or_else(|| positive_window(default_window));
            let (exact_percent, display_percent) = match window {
                Some(window) => {
                    let (exact, display) = tokens_percent(tokens, window);
                    (Some(exact), Some(display))
                }
                None => (None, None),
            };
            return Some(Self {
                basis,
                tokens: Some(tokens),
                window,
                exact_percent,
                display_percent,
                precise: window.is_some(),
                call,
            });
        }
        let pct = reading.occupancy_percent().filter(|pct| pct.is_finite())?;
        let clamped = pct.clamp(0.0, 100.0);
        let exact = if clamped == 0.0 { 0.0 } else { clamped };
        let window = match reading.rail() {
            ReadingRail::Sidecar => positive_window(sidecar_window),
            ReadingRail::Durable => positive_window(durable_window),
        };
        Some(Self {
            basis,
            tokens: None,
            window,
            exact_percent: Some(exact),
            display_percent: Some(floor_percent(exact)),
            precise: exact.fract() != 0.0,
            call,
        })
    }

    pub(crate) fn from_reading(reading: ContextReading, window: Option<u64>) -> Self {
        let basis = reading.basis();
        let call = reading.call();
        let window = positive_window(window);
        if let Some(tokens) = reading.occupancy_tokens() {
            let (exact_percent, display_percent) = match window {
                Some(window) => {
                    let (exact, display) = tokens_percent(tokens, window);
                    (Some(exact), Some(display))
                }
                None => (None, None),
            };
            return Self {
                basis,
                tokens: Some(tokens),
                window,
                exact_percent,
                display_percent,
                precise: window.is_some(),
                call,
            };
        }
        let exact = reading
            .occupancy_percent()
            .filter(|pct| pct.is_finite())
            .map(|pct| {
                let clamped = pct.clamp(0.0, 100.0);
                if clamped == 0.0 { 0.0 } else { clamped }
            });
        Self {
            basis,
            tokens: None,
            window,
            exact_percent: exact,
            display_percent: exact.map(floor_percent),
            precise: exact.is_some_and(|pct| pct.fract() != 0.0),
            call,
        }
    }

    pub(crate) fn from_tokens(tokens: u64, window: Option<u64>) -> Self {
        let window = positive_window(window);
        let (exact_percent, display_percent) = match window {
            Some(window) => {
                let (exact, display) = tokens_percent(tokens, window);
                (Some(exact), Some(display))
            }
            None => (None, None),
        };
        Self {
            basis: ReadingBasis::Measured,
            tokens: Some(tokens),
            window,
            exact_percent,
            display_percent,
            precise: window.is_some(),
            call: None,
        }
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

    pub const fn basis(self) -> ReadingBasis {
        self.basis
    }

    pub const fn is_measured(self) -> bool {
        self.basis.is_measured()
    }

    pub const fn is_estimate(self) -> bool {
        self.basis.is_estimate()
    }

    pub const fn tokens(self) -> Option<u64> {
        self.tokens
    }

    pub const fn window(self) -> Option<u64> {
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

    pub const fn call(self) -> Option<CallSplit> {
        self.call
    }

    pub fn is_nonzero(self) -> bool {
        self.tokens.is_some_and(|tokens| tokens > 0)
            || self.exact_percent.is_some_and(|percent| percent > 0.0)
    }
}

pub(in crate::agents) fn filter_sidecar_decoded(
    decoded: DecodedReading,
    retired: Option<RetiredReading>,
    compacted_unmeasured: bool,
) -> DecodedReading {
    let reading = decoded.reading.and_then(|reading| {
        let reading = match retired {
            Some(retired) => retired.filter_reading(reading)?,
            None => reading,
        };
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
            .filter(|call| !retired.is_some_and(|retired| retired.retires_call(*call)))
    });
    DecodedReading {
        reading,
        unpaired_call,
    }
}

pub(crate) fn join_context_readings(
    sidecar: Option<&super::AgentContext>,
    usage: &crate::agents::AgentUsageSummary,
    retired: Option<RetiredReading>,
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
        .and_then(|reading| match retired {
            Some(retired) => retired.filter_reading(reading),
            None => Some(reading),
        })
        .and_then(|reading| {
            if compacted_unmeasured {
                if !reading.is_nonzero() {
                    return None;
                }
                if reading.is_measured() && reading.call().is_none() {
                    return Some(ContextReading::post_compaction_estimate(
                        reading.occupancy(),
                        reading.observed_at(),
                    ));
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
pub enum ReadingChannel {
    Push,
    HookObserved,
    Mod,
    Local,
    Lifecycle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelReadingShape {
    None,
    Call,
    ProviderAndCall {
        occupancy_only_measure: OccupancyMeasure,
    },
    OccupancyOnly(OccupancyMeasure),
    PluginWire,
}

impl ChannelReadingShape {
    pub const fn reports_tokens(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextReadingShape {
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
    pub const fn for_channel(self, channel: ReadingChannel) -> ChannelReadingShape {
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

    pub const fn reports_tokens(self) -> bool {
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

    pub const fn is_valid(self) -> bool {
        match self {
            Self::None => true,
            Self::Uniform(shape) => shape.reports_tokens(),
            Self::PerChannel { .. } => self.reports_tokens(),
        }
    }
}

pub fn legacy_reading_shim(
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
    let pct = tokens
        .used_percentage_exact
        .and_then(Occupancy::percent)
        .or_else(|| tokens.used_percentage.map(Occupancy::percent_u8));
    let occ = tokens.current_context_tokens.map(Occupancy::tokens).or(pct);
    match shape {
        ChannelReadingShape::None => None,
        ChannelReadingShape::Call => {
            if let Some(scalar) = tokens.current_context_tokens {
                Some(ContextReading::occupancy_only(
                    Occupancy::tokens(scalar),
                    OccupancyMeasure::ProviderFigure,
                    observed_at,
                ))
            } else if let Some(call) = call {
                Some(ContextReading::from_call(call, observed_at))
            } else {
                pct.map(|pct| {
                    ContextReading::occupancy_only(
                        pct,
                        OccupancyMeasure::ProviderFigure,
                        observed_at,
                    )
                })
            }
        }
        ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure,
        } => match (occ, call) {
            (Some(occ), Some(call)) => {
                Some(ContextReading::provider_and_call(occ, call, observed_at))
            }
            (Some(occ), None) => Some(ContextReading::occupancy_only(
                occ,
                occupancy_only_measure,
                observed_at,
            )),
            (None, Some(call)) => Some(ContextReading::from_call(call, observed_at)),
            (None, None) => None,
        },
        ChannelReadingShape::OccupancyOnly(measure) => {
            occ.map(|occ| ContextReading::occupancy_only(occ, measure, observed_at))
        }
        ChannelReadingShape::PluginWire => match (tokens.current_context_tokens, call, pct) {
            (Some(scalar), Some(call), _) => Some(ContextReading::provider_and_call(
                Occupancy::tokens(scalar),
                call,
                observed_at,
            )),
            (None, Some(call), _) => Some(ContextReading::from_call(call, observed_at)),
            (Some(scalar), None, _) => Some(ContextReading::occupancy_only(
                Occupancy::tokens(scalar),
                OccupancyMeasure::CallInput,
                observed_at,
            )),
            (None, None, Some(pct)) => Some(ContextReading::occupancy_only(
                pct,
                OccupancyMeasure::ProviderFigure,
                observed_at,
            )),
            (None, None, None) => None,
        },
    }
}

pub(super) fn normalize_tokens_with_shim(
    kind: &str,
    channel: ReadingChannel,
    tokens: &mut AgentTokenUsage,
    observed_at: Timestamp,
) -> Option<ContextReading> {
    let reading = legacy_reading_shim(kind, channel, tokens, observed_at);
    let legacy_pct = tokens.used_percentage;
    let legacy_rem = tokens.remaining_percentage;
    tokens.clear_reading();
    if let Some(reading) = reading {
        tokens.write_reading_with_legacy_percentages(reading, legacy_pct, legacy_rem);
    }
    reading
}

pub fn legacy_usage_shim(
    kind: &str,
    channel: ReadingChannel,
    usage: &crate::agents::AgentUsageSummary,
    observed_at: Timestamp,
) -> Option<ContextReading> {
    if usage.reading_shape.is_some() {
        return usage.decode_reading(observed_at).reading;
    }
    let Some(spec) = crate::agents::spec_by_kind(kind) else {
        return usage.decode_reading(observed_at).reading;
    };
    let shape = spec.capabilities.context_reading.for_channel(channel);
    let raw_call = usage.raw_call_split();
    let r8_estimate =
        raw_call.is_some_and(CallSplit::is_zero_input) && usage.total_tokens.is_some_and(|t| t > 0);
    let call = (!r8_estimate).then_some(raw_call).flatten();
    let basis = if usage.reading_is_estimate || r8_estimate {
        ReadingBasis::PostCompactionEstimate
    } else {
        ReadingBasis::Measured
    };
    let pct = usage
        .context_pct_exact
        .and_then(Occupancy::percent)
        .or_else(|| usage.context_pct.map(Occupancy::percent_u8));
    let occ = usage.total_tokens.map(Occupancy::tokens).or(pct);
    match shape {
        ChannelReadingShape::None => None,
        ChannelReadingShape::Call => {
            if let Some(call) = call {
                Some(ContextReading::from_call(call, observed_at))
            } else if let Some(total) = usage.total_tokens {
                Some(ContextReading::occupancy_only_with_basis(
                    Occupancy::tokens(total),
                    OccupancyMeasure::ProviderFigure,
                    observed_at,
                    basis,
                ))
            } else {
                pct.map(|pct| {
                    ContextReading::occupancy_only_with_basis(
                        pct,
                        OccupancyMeasure::ProviderFigure,
                        observed_at,
                        basis,
                    )
                })
            }
        }
        ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure,
        } => match (occ, call) {
            (Some(occ), Some(call)) => {
                Some(ContextReading::provider_and_call(occ, call, observed_at))
            }
            (Some(occ), None) => Some(ContextReading::occupancy_only_with_basis(
                occ,
                occupancy_only_measure,
                observed_at,
                basis,
            )),
            (None, Some(call)) => Some(ContextReading::from_call(call, observed_at)),
            (None, None) => None,
        },
        ChannelReadingShape::OccupancyOnly(measure) => occ
            .map(|occ| ContextReading::occupancy_only_with_basis(occ, measure, observed_at, basis)),
        ChannelReadingShape::PluginWire => match (usage.total_tokens, call, pct) {
            (Some(total), Some(call), _) => Some(ContextReading::provider_and_call(
                Occupancy::tokens(total),
                call,
                observed_at,
            )),
            (None, Some(call), _) => Some(ContextReading::from_call(call, observed_at)),
            (Some(total), None, _) => Some(ContextReading::occupancy_only_with_basis(
                Occupancy::tokens(total),
                OccupancyMeasure::CallInput,
                observed_at,
                basis,
            )),
            (None, None, Some(pct)) => Some(ContextReading::occupancy_only_with_basis(
                pct,
                OccupancyMeasure::ProviderFigure,
                observed_at,
                basis,
            )),
            (None, None, None) => None,
        },
    }
}

pub fn normalize_usage_with_shim(
    kind: &str,
    channel: ReadingChannel,
    usage: &mut crate::agents::AgentUsageSummary,
    observed_at: Timestamp,
) -> Option<ContextReading> {
    let reading = legacy_usage_shim(kind, channel, usage, observed_at);
    let legacy_total = usage.total_tokens;
    let legacy_pct = usage.context_pct;
    usage.clear_reading();
    if let Some(reading) = reading {
        usage.write_reading_with_legacy(reading, legacy_total, legacy_pct);
    }
    reading
}
