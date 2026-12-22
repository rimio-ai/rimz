use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::debug;

use crate::agents::PermissionMode;
use crate::ids::{AgentSessionId, AskId, PaneId};
use crate::pane::{PaneRef, RuntimeOwner};

use super::background_script::BackgroundScriptReport;
use super::background_shell::BackgroundShellReport;
use super::context::reading::{
    CallSplit, ContextFill, ContextReading, Occupancy, OccupancyMeasure, ReadingBasis, ReadingBody,
    ReadingShapeMarker, RetiredReading, decode_marked_reading, positive_window, round_percent,
};
use super::lifecycle::LifecycleSignal;
use super::optional_payload_string;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOrigin {
    Fresh,
    Forked,
    SideConversation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchedBy {
    pub kind: crate::ids::AgentKind,
    pub agent_id: AgentSessionId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRecord {
    pub model: Option<String>,
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_section: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReplayHarness {
    pub runtime: Option<super::Runtime>,
    pub discarded_legacy_agent: Option<String>,
}

impl LaunchRecord {
    pub fn replay_or_new(
        record: Option<&Self>,
        model: Option<&str>,
        effort: Option<&str>,
        fast: Option<bool>,
    ) -> Box<Self> {
        Box::new(record.cloned().unwrap_or_else(|| Self {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
            harness: None,
            agent: None,
            fast,
            code_mode: None,
            auto_compact: None,
            loop_section: None,
        }))
    }

    pub(crate) fn replay_harness(&self, session_kind: &str) -> ReplayHarness {
        if let Some(harness) = self
            .harness
            .as_deref()
            .map(str::trim)
            .filter(|raw| !raw.is_empty())
        {
            return ReplayHarness {
                runtime: super::find_runtime(harness).filter(|rt| rt.kind() == session_kind),
                discarded_legacy_agent: None,
            };
        }
        let Some(legacy) = self
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|raw| !raw.is_empty())
        else {
            return ReplayHarness::default();
        };
        match super::find_runtime(legacy) {
            Some(runtime) if runtime.kind() == session_kind => ReplayHarness {
                runtime: Some(runtime),
                discarded_legacy_agent: None,
            },
            _ => ReplayHarness {
                runtime: None,
                discarded_legacy_agent: Some(legacy.to_owned()),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierStamp {
    pub tier: crate::config::tiers::ModelTier,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_tier: Option<crate::config::tiers::ModelTier>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<TierSkip>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unbuildable: Vec<TierUnbuildable>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierUnbuildable {
    pub model: String,
    pub error: String,
}

pub struct TierPass<'a> {
    pub model: &'a str,
    pub reason: String,
    error: Option<&'a str>,
}

impl std::fmt::Display for TierPass<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.model, self.reason)?;
        if f.alternate()
            && let Some(error) = self.error
        {
            write!(f, ": {error}")?;
        }
        Ok(())
    }
}

impl TierStamp {
    pub fn moved(&self) -> bool {
        !self.unbuildable.is_empty() || !self.skipped.is_empty()
    }

    pub fn passes(&self) -> impl Iterator<Item = TierPass<'_>> {
        self.unbuildable
            .iter()
            .map(|pass| TierPass {
                model: &pass.model,
                reason: "not buildable".to_owned(),
                error: Some(&pass.error),
            })
            .chain(self.skipped.iter().map(|pass| TierPass {
                model: &pass.model,
                reason: pass.reason.to_string(),
                error: None,
            }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TierSkip {
    pub model: String,
    #[serde(flatten)]
    pub reason: TierSkipReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum TierSkipReason {
    LoggedOut,
    Exhausted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<jiff::Timestamp>,
    },
    DailyCap {
        spend_usd: serde_json::Number,
        cap_usd: serde_json::Number,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<super::BudgetWindow>,
    },
}

impl TierSkipReason {
    pub const fn cap_window_label(window: Option<super::BudgetWindow>) -> &'static str {
        if matches!(window, Some(super::BudgetWindow::Month)) {
            "monthly"
        } else {
            "daily"
        }
    }
}

impl std::fmt::Display for TierSkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LoggedOut => f.write_str("logged out"),
            Self::Exhausted { until: Some(until) } => write!(f, "exhausted until {until}"),
            Self::Exhausted { until: None } => f.write_str("exhausted"),
            Self::DailyCap {
                spend_usd,
                cap_usd,
                window,
            } => {
                let label = Self::cap_window_label(*window);
                write!(f, "{label} cap: ${spend_usd} of ${cap_usd}")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MiddlewareValue {
    String(String),
    Number(u64),
    Bool(bool),
}

impl std::fmt::Display for MiddlewareValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::String(value) => f.write_str(value),
            Self::Number(value) => write!(f, "{value}"),
            Self::Bool(value) => write!(f, "{value}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiddlewareFieldChange {
    pub field: String,
    #[serde(default)]
    pub before: Option<MiddlewareValue>,
    #[serde(default)]
    pub after: Option<MiddlewareValue>,
}

impl MiddlewareFieldChange {
    pub fn before_display(&self) -> String {
        self.before
            .as_ref()
            .map_or_else(|| "unset".to_owned(), ToString::to_string)
    }

    pub fn after_display(&self) -> String {
        self.after
            .as_ref()
            .map_or_else(|| "unset".to_owned(), ToString::to_string)
    }
}

#[derive(Clone, Debug, Default, Eq, Serialize, Deserialize)]
pub struct MiddlewareStamp {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<MiddlewareFieldChange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    #[serde(skip)]
    assist_pending: bool,
}

impl PartialEq for MiddlewareStamp {
    fn eq(&self, other: &Self) -> bool {
        self.changes == other.changes && self.notes == other.notes
    }
}

impl MiddlewareStamp {
    pub fn new(changes: Vec<MiddlewareFieldChange>, notes: Vec<String>) -> Self {
        Self {
            changes,
            notes,
            assist_pending: false,
        }
    }

    pub(crate) fn from_evaluation(changes: Vec<MiddlewareFieldChange>, notes: Vec<String>) -> Self {
        Self {
            changes,
            notes,
            assist_pending: true,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.notes.is_empty()
    }

    pub(crate) fn records_assist(&self) -> bool {
        self.assist_pending && !self.changes.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowTier {
    Doorway,
    Repo,
    Machine,
}

impl WorkflowTier {
    pub(crate) fn allows_repo(self) -> bool {
        matches!(self, Self::Doorway | Self::Repo)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Automation {
    Loop,
    Workflow {
        workflow: String,
        step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depth: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<WorkflowTier>,
    },
}

impl Automation {
    pub(crate) fn workflow_depth(&self) -> u32 {
        match self {
            Self::Loop => 0,
            Self::Workflow { depth, .. } => depth.unwrap_or(0) + 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportTo {
    #[default]
    Launcher,
    Nobody,
}

impl ReportTo {
    pub(crate) const fn is_launcher(&self) -> bool {
        matches!(self, Self::Launcher)
    }

    pub const fn resolve(explicit: Option<bool>, under_fire: bool, one_task: bool) -> Self {
        match explicit {
            Some(true) => Self::Launcher,
            Some(false) => Self::Nobody,
            None if under_fire || one_task => Self::Launcher,
            None => Self::Nobody,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<Automation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub untrusted_checkout: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub molted_from: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Box<LaunchRecord>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<Box<TierStamp>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub middleware: Option<Box<MiddlewareStamp>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub labels: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_kind: Option<crate::ids::AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_depth: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launched_by: Option<Box<LaunchedBy>>,
    #[serde(default, skip_serializing_if = "ReportTo::is_launcher")]
    pub report_to: ReportTo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_scope: Option<crate::config::effective::ProfileScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<crate::ids::LoginName>,
    #[serde(flatten, with = "crate::agents::definition::durable_opt_mode")]
    pub mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::config::Isolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_mode: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_task: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loop_booked_by: Vec<LaunchedBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_on: Option<crate::config::CheckOn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_fire: Option<crate::ids::FireId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_ordinal: Option<u32>,
    #[serde(default, skip_serializing)]
    pub channel: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::ids::deserialize_lane_lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub lane: Option<crate::ids::Lane>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_ordinal: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
pub struct SubagentCorrelationInput<'a> {
    pub child_agent_id: &'a AgentSessionId,
    pub child_workspace: Option<&'a Path>,
    pub parent_agent_id: &'a AgentSessionId,
    pub parent_workspace: Option<&'a Path>,
    pub parent_transcript_path: Option<&'a Path>,
    pub login_env: &'a std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubagentCorrelation {
    pub agent_name: Option<String>,
    pub role: Option<String>,
    pub task: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub struct SubagentSpawnInput<'a> {
    pub parent_agent_id: &'a AgentSessionId,
    pub parent_transcript_path: Option<&'a Path>,
    pub parent_workspace: Option<&'a Path>,
    pub login_env: &'a std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpawnedSubagent {
    pub child_agent_id: AgentSessionId,
    pub agent_name: Option<String>,
    pub role: Option<String>,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub usage: AgentUsageSummary,
    pub finished: bool,
    pub interrupted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentUsageSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_capacity: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_write_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fresh_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reading_shape: Option<ReadingShapeMarker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_pct_exact: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reading_is_estimate: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    reading_cleared: bool,
}

impl AgentUsageSummary {
    pub(crate) fn from_reading(reading: ContextReading) -> Self {
        let mut usage = Self::default();
        usage.write_reading(reading);
        usage
    }

    pub(crate) fn cleared() -> Self {
        Self {
            reading_cleared: true,
            ..Self::default()
        }
    }

    pub(crate) const fn is_reading_cleared(&self) -> bool {
        self.reading_cleared
    }

    pub(crate) const fn has_marked_reading(&self) -> bool {
        self.reading_shape.is_some()
    }

    #[cfg(test)]
    pub(crate) const fn reading_shape(&self) -> Option<ReadingShapeMarker> {
        self.reading_shape
    }

    pub(crate) fn with_context_window(mut self, window: Option<u64>) -> Self {
        self.context_window = window;
        self
    }

    pub(crate) fn with_run_total_tokens(mut self, total: Option<u64>) -> Self {
        self.run_total_tokens = total;
        self
    }

    #[cfg(test)]
    pub(crate) fn from_call_split(
        fresh: Option<u64>,
        cache_write: Option<u64>,
        cache_read: Option<u64>,
        output: Option<u64>,
    ) -> Self {
        let mut usage = Self::default();
        usage.set_call_split(fresh, cache_write, cache_read, output);
        usage
    }

    #[cfg(test)]
    pub(crate) fn from_tokens(tokens: u64) -> Self {
        let mut usage = Self::default();
        usage.set_tokens(tokens);
        usage
    }

    #[cfg(test)]
    pub(crate) fn from_percent(percent: u8) -> Self {
        let mut usage = Self::default();
        usage.set_percent(percent);
        usage
    }

    #[cfg(test)]
    pub(crate) fn set_call_split(
        &mut self,
        fresh: Option<u64>,
        cache_write: Option<u64>,
        cache_read: Option<u64>,
        output: Option<u64>,
    ) {
        let call = CallSplit::new(fresh, cache_write, cache_read, output)
            .expect("test call split must include an input bucket");
        self.write_reading(ContextReading::from_call(call, jiff::Timestamp::UNIX_EPOCH));
    }

    #[cfg(test)]
    pub(crate) fn set_tokens(&mut self, tokens: u64) {
        self.write_reading(ContextReading::occupancy_only(
            Occupancy::tokens(tokens),
            OccupancyMeasure::CallInput,
            jiff::Timestamp::UNIX_EPOCH,
        ));
    }

    #[cfg(test)]
    pub(crate) fn set_percent(&mut self, percent: u8) {
        self.write_reading(ContextReading::occupancy_only(
            Occupancy::percent_u8(percent),
            OccupancyMeasure::ProviderFigure,
            jiff::Timestamp::UNIX_EPOCH,
        ));
    }

    #[cfg(test)]
    pub(crate) fn reading_tokens(&self) -> Option<u64> {
        self.reading().and_then(ContextReading::occupancy_tokens)
    }

    #[cfg(test)]
    pub(crate) fn reading_percent(&self) -> Option<u8> {
        self.reading().and_then(|reading| {
            reading
                .occupancy_percent()
                .or_else(|| reading.companion_percent())
                .map(round_percent)
        })
    }

    #[cfg(test)]
    pub(crate) fn reading_call(&self) -> Option<CallSplit> {
        self.reading().and_then(ContextReading::call)
    }

    fn raw_call_split(&self) -> Option<CallSplit> {
        CallSplit::new(
            self.fresh_input_tokens,
            self.cache_write_input_tokens,
            self.cache_read_input_tokens,
            self.output_tokens,
        )
    }

    pub fn reading(&self) -> Option<ContextReading> {
        if self.reading_cleared {
            return None;
        }
        let observed_at = jiff::Timestamp::UNIX_EPOCH;
        let raw_call = self.raw_call_split();
        let pct = self
            .context_pct_exact
            .and_then(Occupancy::percent)
            .or_else(|| self.context_pct.map(Occupancy::percent_u8));
        let occ = self.total_tokens.map(Occupancy::tokens).or(pct);
        let basis = if self.reading_is_estimate {
            ReadingBasis::PostCompactionEstimate
        } else {
            ReadingBasis::Measured
        };
        if let Some(marker) = self.reading_shape {
            return decode_marked_reading(
                marker,
                occ,
                raw_call,
                self.context_pct_exact,
                basis,
                observed_at,
            );
        }
        let companion_percent = positive_window(self.context_window)
            .is_none()
            .then(|| pct.and_then(Occupancy::as_percent))
            .flatten();
        match (raw_call, self.total_tokens, pct) {
            (Some(call), _, _) => Some(
                ContextReading::from_call(call, observed_at)
                    .with_optional_companion_percent(companion_percent),
            ),
            (None, Some(total), _) => Some(
                ContextReading::occupancy_only_with_basis(
                    Occupancy::tokens(total),
                    OccupancyMeasure::ProviderFigure,
                    observed_at,
                    basis,
                )
                .with_optional_companion_percent(companion_percent),
            ),
            (None, None, Some(pct)) => Some(ContextReading::occupancy_only_with_basis(
                pct,
                OccupancyMeasure::ProviderFigure,
                observed_at,
                basis,
            )),
            (None, None, None) => None,
        }
    }

    pub(crate) fn clear_reading(&mut self) {
        self.context_pct = None;
        self.total_tokens = None;
        self.cache_read_input_tokens = None;
        self.cache_write_input_tokens = None;
        self.fresh_input_tokens = None;
        self.output_tokens = None;
        self.reading_shape = None;
        self.context_pct_exact = None;
        self.reading_is_estimate = false;
        self.reading_cleared = false;
    }

    pub(crate) fn write_reading(&mut self, reading: ContextReading) {
        self.clear_reading();
        self.reading_shape = Some(reading.shape_marker());
        self.reading_is_estimate = reading.is_estimate();
        match reading.body() {
            ReadingBody::Call(call) => {
                self.write_call_fields(call);
                self.total_tokens = Some(call.input_tokens());
            }
            ReadingBody::ProviderAndCall { occupancy, call } => {
                self.write_call_fields(call);
                self.write_occupancy_fields(occupancy);
            }
            ReadingBody::OccupancyOnly { occupancy, .. } => {
                self.write_occupancy_fields(occupancy);
            }
        }
        if let Some(percent) = reading.companion_percent() {
            self.context_pct_exact = Some(percent);
            self.context_pct = Some(round_percent(percent));
        }
    }

    fn write_call_fields(&mut self, call: CallSplit) {
        self.fresh_input_tokens = call.raw_fresh_input();
        self.cache_write_input_tokens = call.raw_cache_write();
        self.cache_read_input_tokens = call.raw_cache_read();
        self.output_tokens = call.raw_output();
    }

    fn write_occupancy_fields(&mut self, occupancy: Occupancy) {
        if let Some(tokens) = occupancy.as_tokens() {
            self.total_tokens = Some(tokens);
        } else if let Some(percent) = occupancy.as_percent() {
            self.context_pct_exact = Some(percent);
            self.context_pct = occupancy.rounded_percent();
        }
    }

    pub(crate) fn same_provider_facts(&self, other: &Self) -> bool {
        self.reading() == other.reading()
            && self.reading_cleared == other.reading_cleared
            && self.context_window == other.context_window
            && self.context_capacity == other.context_capacity
            && self.run_total_tokens == other.run_total_tokens
    }

    pub(crate) fn merge(&self, prior: Option<&Self>, default_window: Option<u64>) -> Self {
        let prior = prior.cloned().unwrap_or_default();
        let (context_window, context_capacity) = if self.context_window.is_some() {
            (self.context_window, self.context_capacity)
        } else {
            (prior.context_window, prior.context_capacity)
        };
        let run_total_tokens = self.run_total_tokens.or(prior.run_total_tokens);
        let incoming_has_reading = self.reading().is_some();
        let mut merged = if self.reading_cleared {
            Self {
                context_window,
                context_capacity,
                run_total_tokens,
                ..Self::default()
            }
        } else if incoming_has_reading {
            Self {
                context_pct: self.context_pct,
                context_window,
                context_capacity,
                total_tokens: self.total_tokens,
                run_total_tokens,
                cache_read_input_tokens: self.cache_read_input_tokens,
                cache_write_input_tokens: self.cache_write_input_tokens,
                fresh_input_tokens: self.fresh_input_tokens,
                output_tokens: self.output_tokens,
                reading_shape: self.reading_shape,
                context_pct_exact: self.context_pct_exact,
                reading_is_estimate: self.reading_is_estimate,
                reading_cleared: false,
            }
        } else {
            Self {
                context_pct: None,
                context_window,
                context_capacity,
                total_tokens: prior.total_tokens,
                run_total_tokens,
                cache_read_input_tokens: prior.cache_read_input_tokens,
                cache_write_input_tokens: prior.cache_write_input_tokens,
                fresh_input_tokens: prior.fresh_input_tokens,
                output_tokens: prior.output_tokens,
                reading_shape: prior.reading_shape,
                context_pct_exact: prior.context_pct_exact,
                reading_is_estimate: prior.reading_is_estimate,
                reading_cleared: false,
            }
        };
        let derived_pct = |usage: &Self| {
            let reading = usage.reading()?;
            let window = if reading.occupancy_tokens().is_some() {
                usage.context_window.or(default_window)
            } else {
                usage.context_window
            };
            ContextFill::from_reading(reading, window).display_percent()
        };
        merged.context_pct = if self.reading_cleared {
            None
        } else if incoming_has_reading {
            self.context_pct.or_else(|| derived_pct(&merged))
        } else if self.context_window.is_some() {
            derived_pct(&merged).or(prior.context_pct)
        } else {
            prior.context_pct.or_else(|| derived_pct(&merged))
        };
        merged
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskQueueEdit {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_all: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queued: Vec<QueuedQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered: Vec<AnsweredQuestion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<AskId>,
    pub native_key: String,
    pub detail: String,
    pub question: crate::transcript::AskQuestion,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnsweredQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<AskId>,
    pub native_key: String,
    pub answer: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentLifecycleObservation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_screen: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_snapshot: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    #[serde(flatten)]
    pub launch: LaunchParams,
    pub signal: LifecycleSignal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_outcome: Option<super::SubagentOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<super::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_queue: Option<AskQueueEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_process_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_owner: Option<RuntimeOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<super::SanitizedPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<SessionOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_from: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_evidence: Option<RetiredReading>,
    #[serde(default, flatten)]
    pub usage: AgentUsageSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_stamp: Option<PaneRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_agent_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_shells: Option<BackgroundShellReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_scripts: Option<BackgroundScriptReport>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub script_ask: bool,
}

impl AgentLifecycleObservation {
    pub fn new(agent_id: Option<AgentSessionId>, signal: LifecycleSignal) -> Self {
        Self {
            agent_id,
            on_screen: None,
            state_snapshot: None,
            agent_name: None,
            launch_id: None,
            launch: LaunchParams::default(),
            signal,
            subagent_outcome: None,
            end_reason: None,
            ask_queue: None,
            agent_pid: None,
            account_key: None,
            agent_process_start: None,
            runtime_owner: None,
            worktree_path: None,
            worktree_branch: None,
            task: None,
            prompt: None,
            description: None,
            transcript_path: None,
            origin: None,
            compacted_from: None,
            retired_context_tokens: None,
            compaction_evidence: None,
            usage: AgentUsageSummary::default(),
            pane_id: None,
            pane_stamp: None,
            parent_agent_id: None,
            background_shells: None,
            background_scripts: None,
            script_ask: false,
        }
    }

    pub(crate) fn is_state_snapshot(&self) -> bool {
        self.state_snapshot == Some(true)
    }

    pub(crate) const ASK_CALL_RESOLVED_EVENT: &'static str = "AskCallResolved";

    pub(crate) fn assign_ask_ids<S: std::borrow::Borrow<super::AgentState>>(
        &mut self,
        prior_state: impl FnOnce(&AgentSessionId) -> Option<S>,
    ) {
        if let LifecycleSignal::AwaitingInput { ask_id, .. } = &mut self.signal {
            ask_id.get_or_insert_with(crate::ids::AskId::new);
        }
        if let Some(edit) = &mut self.ask_queue {
            let prior = self.agent_id.as_ref().and_then(prior_state);
            let find_id = |key: &str| {
                prior
                    .as_ref()?
                    .borrow()
                    .queued_asks
                    .iter()
                    .find(|ask| ask.native_key == key)
                    .map(|ask| ask.id.clone())
            };
            for question in &mut edit.queued {
                question.ask_id =
                    Some(find_id(&question.native_key).unwrap_or_else(crate::ids::AskId::new));
            }
            for answer in &mut edit.answered {
                answer.ask_id = find_id(&answer.native_key);
            }
        }
    }

    pub(crate) fn resolved_keyed_ask<S: std::borrow::Borrow<super::AgentState>>(
        &self,
        agent: &super::AgentDefinition,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
        prior_state: impl FnOnce(&AgentSessionId) -> Option<S>,
    ) -> Option<Self> {
        let incoming_key = match &self.signal {
            LifecycleSignal::ToolUsed {
                native_key: Some(key),
                ..
            } => Some(key),
            LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: true,
                ..
            } => None,
            _ => return None,
        };
        if self.parent_agent_id.is_some() {
            return None;
        }
        let agent_id = self.agent_id.as_ref()?;
        let open_key = prior_state(agent_id)
            .filter(|state| state.borrow().status == super::AgentStatus::Waiting)
            .and_then(|state| state.borrow().open_ask.as_ref()?.native_key.clone())?;
        if incoming_key == Some(&open_key)
            || !agent.tool_call_resolved(payload, &open_key, login_env)
        {
            return None;
        }
        Some(Self::new(
            Some(agent_id.clone()),
            LifecycleSignal::ToolUsed {
                effect: super::lifecycle::ToolEffect::Observed,
                name: None,
                native_key: Some(open_key),
                turn_id: None,
            },
        ))
    }

    pub(crate) fn ask_queue_transcript_entries(
        &self,
        include_queued: bool,
        mut make_entry: impl FnMut(
            crate::transcript::TranscriptKind,
            String,
        ) -> crate::transcript::TranscriptEntry,
        mut is_auto_approved: impl FnMut(&crate::ids::AskId) -> bool,
    ) -> (
        Vec<crate::transcript::TranscriptEntry>,
        Vec<crate::transcript::TranscriptEntry>,
    ) {
        let Some(edit) = &self.ask_queue else {
            return (Vec::new(), Vec::new());
        };
        let mut asks = Vec::new();
        if include_queued {
            for question in &edit.queued {
                let mut entry = make_entry(crate::transcript::TranscriptKind::Ask, String::new());
                entry.id = question.ask_id.clone();
                entry.questions = vec![question.question.clone()];
                asks.push(entry);
            }
        }
        let mut answers = Vec::new();
        for answer in &edit.answered {
            let Some(id) = &answer.ask_id else { continue };
            let mut entry = make_entry(
                crate::transcript::TranscriptKind::Answer,
                answer.answer.clone(),
            );
            entry.id = Some(id.clone());
            let from = if is_auto_approved(id) {
                crate::transcript::HARNESS_FROM
            } else {
                crate::transcript::HUMAN_FROM
            };
            entry.from = Some(from.to_owned());
            entry.answers = vec![crate::transcript::AskAnswer {
                question: None,
                chosen: vec![answer.answer.clone()],
                note: None,
            }];
            answers.push(entry);
        }
        (asks, answers)
    }

    pub(crate) fn blocking_ask_transcript_entry(
        &self,
        assistant_message: Option<&str>,
        questions: &[crate::transcript::AskQuestion],
        make_entry: impl FnOnce(
            crate::transcript::TranscriptKind,
            String,
        ) -> crate::transcript::TranscriptEntry,
    ) -> Option<crate::transcript::TranscriptEntry> {
        if self.parent_agent_id.is_some() || questions.is_empty() {
            return None;
        }
        let LifecycleSignal::AwaitingInput { ask_id, .. } = &self.signal else {
            return None;
        };
        let mut entry = make_entry(
            crate::transcript::TranscriptKind::Ask,
            assistant_message.unwrap_or_default().trim().to_owned(),
        );
        entry.id = ask_id.clone();
        entry.questions = questions.to_vec();
        Some(entry)
    }

    pub(crate) fn with_worktree_from_payload(mut self, payload: &Value) -> Self {
        self.worktree_path = optional_payload_string(payload, &["worktree_path", "cwd"]);
        self.worktree_branch = optional_payload_string(payload, &["worktree_branch"]);
        self
    }

    pub(crate) fn spawned_subagents<E: std::borrow::Borrow<BTreeMap<String, String>>>(
        &self,
        agent: &super::AgentDefinition,
        default_workspace: Option<&Path>,
        login_env: impl FnOnce() -> E,
    ) -> Vec<SpawnedSubagent> {
        if self.parent_agent_id.is_some()
            || !matches!(
                self.signal,
                LifecycleSignal::ToolUsed { .. } | LifecycleSignal::TurnEnded { .. }
            )
        {
            return Vec::new();
        }
        let Some(parent_id) = self.agent_id.as_ref() else {
            return Vec::new();
        };
        let login_env = login_env();
        agent.spawned_subagents(SubagentSpawnInput {
            parent_agent_id: parent_id,
            parent_transcript_path: self.transcript_path.as_deref().map(Path::new),
            parent_workspace: self
                .worktree_path
                .as_deref()
                .map(Path::new)
                .or(default_workspace),
            login_env: login_env.borrow(),
        })
    }

    pub(crate) fn correlate_subagent<'a, I, E>(
        &mut self,
        agent: &super::AgentDefinition,
        prior_agents: I,
        default_workspace: &Path,
        opens_native_subagent: bool,
        login_env: impl FnOnce() -> E,
    ) where
        I: IntoIterator<Item = &'a super::AgentState>,
        I::IntoIter: Clone,
        E: std::borrow::Borrow<BTreeMap<String, String>>,
    {
        self.correlate_subagent_inner(
            agent,
            prior_agents,
            default_workspace,
            opens_native_subagent,
            login_env,
        );
        if !matches!(self.signal, LifecycleSignal::SubagentStopped { .. }) {
            self.subagent_outcome = None;
        }
        if self.parent_agent_id.is_some() || !matches!(self.signal, LifecycleSignal::Ended) {
            self.end_reason = None;
        }
    }

    fn correlate_subagent_inner<'a, I, E>(
        &mut self,
        agent: &super::AgentDefinition,
        prior_agents: I,
        default_workspace: &Path,
        opens_native_subagent: bool,
        login_env: impl FnOnce() -> E,
    ) where
        I: IntoIterator<Item = &'a super::AgentState>,
        I::IntoIter: Clone,
        E: std::borrow::Borrow<BTreeMap<String, String>>,
    {
        if self.parent_agent_id.is_some() {
            return;
        }
        let Some(child_id) = self.agent_id.clone() else {
            return;
        };
        let prior_iter = prior_agents.into_iter();
        let prior_state = prior_iter
            .clone()
            .find(|state| state.kind == agent.spec().kind && state.agent_id == child_id);
        if prior_state.is_some_and(|state| state.launch_depth.is_some()) {
            return;
        }
        if let Some(parent_id) = prior_state
            .and_then(|state| state.parent_agent_id.clone())
            .filter(|parent_id| *parent_id != child_id)
        {
            self.parent_agent_id = Some(parent_id);
            if !self.is_state_snapshot() {
                normalize_correlated_subagent_signal(self);
            }
            return;
        }
        if self.is_state_snapshot()
            || !matches!(
                self.signal,
                LifecycleSignal::TurnStarted { .. }
                    | LifecycleSignal::TurnEnded {
                        parked_on_background: false,
                        ..
                    }
            )
        {
            return;
        }
        let (Some(pane_id), Some(child_workspace)) = (
            self.pane_id.as_ref(),
            self.worktree_path.as_deref().map(Path::new),
        ) else {
            return;
        };
        let mut candidates = prior_iter
            .filter(|state| {
                state.kind.as_str() == agent.spec().kind
                    && state.agent_id != child_id
                    && state
                        .pane
                        .as_ref()
                        .is_some_and(|pane| pane.pane_id == *pane_id)
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|state| std::cmp::Reverse(state.last_activity));
        let parent_workspace = |candidate: &super::AgentState| {
            candidate
                .worktree_path
                .as_deref()
                .map_or_else(|| default_workspace.to_path_buf(), PathBuf::from)
        };
        let pane_root = {
            let mut live_roots = candidates.iter().filter(|state| {
                state.parent_agent_id.is_none()
                    && state.ended_at.is_none()
                    && !state.agent_id.is_provisional()
            });
            match (live_roots.next(), live_roots.next()) {
                (Some(root), None)
                    if opens_native_subagent
                        && same_existing_canonical_path(
                            child_workspace,
                            &parent_workspace(root),
                        ) =>
                {
                    Some(root.agent_id.clone())
                }
                _ => None,
            }
        };
        if candidates.len() > MAX_SUBAGENT_PARENT_CANDIDATES {
            debug!(
                kind = agent.spec().kind,
                child_id = child_id.as_str(),
                candidates = candidates.len(),
                "lifecycle: skipped the subagent transcript scan because the pane-local parent set exceeded its bound",
            );
            candidates.clear();
        }

        let matched = if !candidates.is_empty() {
            let login_env = login_env();
            let login_env = login_env.borrow();
            let mut matched = candidates.into_iter().filter_map(|candidate| {
                let candidate_workspace = parent_workspace(candidate);
                let correlation = agent.correlate_subagent(SubagentCorrelationInput {
                    child_agent_id: &child_id,
                    child_workspace: Some(child_workspace),
                    parent_agent_id: &candidate.agent_id,
                    parent_workspace: Some(&candidate_workspace),
                    parent_transcript_path: candidate.transcript_path.as_deref().map(Path::new),
                    login_env,
                })?;
                let root_parent = candidate
                    .parent_agent_id
                    .as_ref()
                    .unwrap_or(&candidate.agent_id)
                    .clone();
                let root_parent_kind = candidate
                    .parent_agent_kind
                    .as_ref()
                    .unwrap_or(&candidate.kind)
                    .clone();
                (root_parent != child_id).then_some((root_parent, root_parent_kind, correlation))
            });
            match (matched.next(), matched.next()) {
                (Some(hit), None) => Some(hit),
                (Some(_), Some(_)) => {
                    debug!(
                        kind = agent.spec().kind,
                        child_id = child_id.as_str(),
                        "lifecycle: ambiguous pane-local subagent parents — correlation quarantined",
                    );
                    return;
                }
                (None, _) => None,
            }
        } else {
            None
        };
        let Some((parent_id, parent_kind, correlation)) = matched else {
            if let Some(parent_id) = pane_root {
                self.parent_agent_id = Some(parent_id);
                normalize_correlated_subagent_signal(self);
            }
            return;
        };
        self.parent_agent_id = Some(parent_id);
        if parent_kind.as_str() != agent.spec().kind {
            self.launch.parent_agent_kind = Some(parent_kind);
        }
        self.agent_name = correlation.agent_name;
        self.launch.role = correlation.role;
        self.task = correlation.task;
        self.prompt = super::SanitizedPrompt::new(correlation.prompt.as_deref());
        self.launch.model = correlation.model;
        normalize_correlated_subagent_signal(self);
    }
}

const MAX_SUBAGENT_PARENT_CANDIDATES: usize = 64;

fn same_existing_canonical_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn normalize_correlated_subagent_signal(observation: &mut AgentLifecycleObservation) {
    observation.signal = match observation.signal {
        LifecycleSignal::TurnStarted { .. } => LifecycleSignal::SubagentStarted,
        LifecycleSignal::TurnEnded {
            errored,
            parked_on_background: false,
            ..
        } => LifecycleSignal::SubagentStopped { errored },
        ref signal => signal.clone(),
    };
}

pub(in crate::agents) fn payload_context_pct(payload: &Value, fallback: Option<u8>) -> Option<u8> {
    payload
        .get("context_pct")
        .or_else(|| payload.get("context_window_pct"))
        .and_then(Value::as_u64)
        .map(|pct| pct.min(100) as u8)
        .or(fallback)
}

pub(in crate::agents) fn payload_total_tokens(
    payload: &Value,
    fallback: Option<u64>,
) -> Option<u64> {
    payload
        .get("total_tokens")
        .or_else(|| payload.get("token_count"))
        .and_then(Value::as_u64)
        .or(fallback)
}

const NON_MODE_CONTEXT_OBSERVATION_KEYS: &[&str] = &[
    "model",
    "model_provider",
    "provider",
    "effort",
    "rate_limits",
    "total_cost_usd",
    "context_window",
    "total_tokens",
    "context_pct",
];

pub(in crate::agents) fn payload_has_context_observation(payload: &Value) -> bool {
    payload_has_non_mode_context_observation(payload) || payload.get("permission_mode").is_some()
}

pub(in crate::agents) fn payload_has_non_mode_context_observation(payload: &Value) -> bool {
    NON_MODE_CONTEXT_OBSERVATION_KEYS
        .iter()
        .any(|key| payload.get(key).is_some())
}

#[cfg(test)]
mod tests;
