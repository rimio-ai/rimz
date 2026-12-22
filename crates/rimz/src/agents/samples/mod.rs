use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::fs;
use std::path::{Component, Path, PathBuf};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::context::AgentSessionUsage;
use crate::agents::definition::PermissionMode;
use crate::agents::lifecycle::{AskKind, TurnPhase};
use crate::agents::registry::BUILTINS;
use crate::agents::state::AgentStatus;
use crate::agents::transcript::TranscriptRole;
use crate::ids::AgentSessionId;

mod scenarios;

pub(crate) use scenarios::SCENARIOS;

pub(crate) const PROVIDER_HOME_TOKEN: &str = "{{provider_home}}";
pub(crate) const HOME_TOKEN: &str = "{{home}}";
pub(crate) const WORKSPACE_TOKEN: &str = "{{workspace}}";
pub(crate) const TRIM_STAMP_LEN: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Provenance {
    Captured,
    SourceDerived,
    Synthetic,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sample {
    pub adapter: String,
    pub version: String,
    pub scenario: String,
    pub provenance: Provenance,
    pub citation: String,
    pub clock_epoch: Timestamp,
    pub workspace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_stamp: Option<String>,
    pub steps: Vec<Step>,
}

#[derive(Debug)]
pub(crate) struct LoadedSample {
    pub path: PathBuf,
    pub sample: Sample,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Step {
    Input(InputStep),
    Checkpoint(Box<Checkpoint>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InputStep {
    pub offset_ms: u32,
    pub channel: ChannelInput,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileRoot {
    #[default]
    ProviderHome,
    Home,
    Workspace,
}

impl FileRoot {
    fn is_default(&self) -> bool {
        *self == Self::ProviderHome
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SqliteTable {
    pub ddl: String,
    pub rows: Vec<BTreeMap<String, Value>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ChannelInput {
    Hook {
        event: String,
        payload: Value,
    },
    Statusline {
        payload: Value,
    },
    Mod {
        payload: Value,
    },
    Transcript {
        path: String,
        rows: Vec<Value>,
    },
    SessionFile {
        path: String,
        rows: Vec<Value>,
    },
    File {
        #[serde(default, skip_serializing_if = "FileRoot::is_default")]
        root: FileRoot,
        path: String,
        content: String,
    },
    Sqlite {
        #[serde(default, skip_serializing_if = "FileRoot::is_default")]
        root: FileRoot,
        path: String,
        tables: BTreeMap<String, SqliteTable>,
    },
    ProbeResponse {
        response: CapturedProbe,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "transport", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CapturedProbe {
    Subprocess {
        program: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        exit_code: i32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        stdout: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        stderr: String,
    },
    Http {
        url: String,
        status: u16,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        body: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountPlan {
    pub tier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountWindowScope {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_mins: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<CheckpointAccountWindowScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percentage: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_offset_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckpointAccountStatus {
    LoggedIn,
    LoggedOut,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountLogin {
    pub status: CheckpointAccountStatus,
    pub panel_present: bool,
    pub panel_logged_in: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointAccountExtraCredits {
    Disabled,
    Unlimited,
    Known {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        used_usd_micros: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remaining_usd_micros: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit_usd_micros: Option<u64>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckpointAccountEntitlement {
    Ok,
    Lapsed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointPromptCacheClock {
    pub ceiling_secs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request_offset_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAccountCapacity {
    pub key: String,
    pub units: u32,
    pub unit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointToolRepeat {
    pub tool: String,
    pub count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointReportedContextWindow {
    pub size: u64,
    pub capacity: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointCompactionScale {
    pub compact_at: u64,
    pub percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precise_percent_bps: Option<u16>,
    pub window_percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_precise_percent_bps: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointPostCompactionEstimate {
    pub compacted_unmeasured: bool,
    pub total_tokens: u64,
    pub estimated_percent_bps: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSessionUsage {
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

impl CheckpointSessionUsage {
    pub(crate) fn is_zero(&self) -> bool {
        self.input_tokens.unwrap_or(0) == 0
            && self.output_tokens.unwrap_or(0) == 0
            && self.cache_creation_input_tokens.unwrap_or(0) == 0
            && self.cache_read_input_tokens.unwrap_or(0) == 0
            && self.thinking_tokens.unwrap_or(0) == 0
    }
}

impl From<&AgentSessionUsage> for CheckpointSessionUsage {
    fn from(usage: &AgentSessionUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
            thinking_tokens: usage.thinking_tokens,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSessionElapsed {
    pub total_duration_ms: u64,
    pub total_api_duration_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSessionLinesChanged {
    pub total_lines_added: u64,
    pub total_lines_removed: u64,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryEffort {
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub display_total: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_write_usd_micros: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryMessage {
    pub role: TranscriptRole,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistorySpend {
    pub sessions: u32,
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_pct: Option<u8>,
    pub usd_micros: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub cache_write_usd_micros: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, u64>,
}

impl CheckpointHistorySpend {
    pub(crate) fn display_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
    }

    pub(crate) fn has_spend(&self) -> bool {
        self.display_tokens() > 0 || self.usd_micros > 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryModel {
    pub tokens: u64,
    pub usd_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryProvider {
    pub sessions: u32,
    pub tokens: u64,
    pub usd_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_sec: Option<u64>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistoryFastPricing {
    pub fast_entries: usize,
    pub standard_entries: usize,
    pub fast_usd_micros: u64,
    pub fast_as_standard_usd_micros: u64,
    pub standard_usd_micros: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistorySpendDedup {
    pub raw_entries: usize,
    pub counted_entries: usize,
    pub raw_tokens: u64,
    pub counted_tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointHistorySubagentSpend {
    pub stats_entries: usize,
    pub stats_tokens: u64,
    pub stats_usd_micros: u64,
    pub effort_subagents: usize,
    pub effort_tokens: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointOpenAsk {
    Absent,
    Present { kind: AskKind, ordinal: u32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckpointOpenAskEvent {
    #[default]
    None,
    KeptUnrelatedTool,
    KeptParkedTurnEnd,
    KeptOther,
    RetiredErrorTurnEnd,
    RetiredResume,
    RetiredSubagentAskAnswered,
    RetiredOther,
}

impl CheckpointOpenAskEvent {
    pub(crate) const fn is_retired(self) -> bool {
        matches!(
            self,
            Self::RetiredErrorTurnEnd
                | Self::RetiredResume
                | Self::RetiredSubagentAskAnswered
                | Self::RetiredOther
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckpointAskDelivery {
    Blocking,
    Async,
    Raised,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAskOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAskQuestion {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<CheckpointAskOption>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointAskOwner {
    #[default]
    Parent,
    Child {
        child_id: String,
    },
}

impl CheckpointAskOwner {
    pub(crate) fn is_parent(&self) -> bool {
        matches!(self, Self::Parent)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointListedAsk {
    #[serde(default, skip_serializing_if = "CheckpointAskOwner::is_parent")]
    pub owner: CheckpointAskOwner,
    pub ordinal: u32,
    pub kind: AskKind,
    pub delivery: CheckpointAskDelivery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<CheckpointAskQuestion>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointQueuedAsk {
    pub ordinal: u32,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointAskAnswer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chosen: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointRecordedAnswer {
    pub ask_ordinal: u32,
    pub answers: Vec<CheckpointAskAnswer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointFolderTrust {
    Absent,
    Decided,
    Restricted { answer_location: String },
    Undecided { answer_location: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointHookTrust {
    Absent,
    Trusted,
    HooksMissing,
    HooksDisabled,
    HooksUntrusted {
        hooks: String,
        fix: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<String>,
    },
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn turn_phase_is_idle(phase: &TurnPhase) -> bool {
    *phase == TurnPhase::Idle
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(
    tag = "kind",
    content = "count",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum CheckpointSubAgentTokens {
    Window(u64),
    Total(u64),
}

impl CheckpointSubAgentTokens {
    pub(crate) const fn count(self) -> u64 {
        match self {
            Self::Window(count) | Self::Total(count) => count,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSubAgent {
    pub id: String,
    pub provider_native: bool,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<CheckpointSubAgentTokens>,
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<crate::agents::SubagentOutcome>,
    #[serde(default, skip_serializing_if = "turn_phase_is_idle")]
    pub phase: TurnPhase,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compacting: bool,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub compaction_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micro_usd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_offset_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSubAgentHeading {
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micro_usd: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointSubagentTurnDedup {
    pub raw_tokens: u64,
    pub raw_usd_micros: u64,
    pub raw_child_tokens: u64,
    pub raw_child_usd_micros: u64,
    pub stats_tokens: u64,
    pub stats_usd_micros: u64,
    pub stats_child_tokens: u64,
    pub stats_child_usd_micros: u64,
    pub effort_tokens: u64,
    pub effort_usd_micros: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub effort_subagent_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub effort_subagent_usd_micros: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum CheckpointTool {
    Absent,
    Present {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },
}

impl CheckpointTool {
    pub(super) fn from_tool(tool: Option<&crate::agent_activity::ToolUse>) -> Self {
        match tool {
            Some(tool) => Self::Present {
                name: tool.name.clone(),
                target: tool.target.clone(),
            },
            None => Self::Absent,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum CheckpointPlanBody {
    Absent,
    Present { excerpt: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CheckpointDelegatedWait {
    Absent,
    Present {
        child_id: String,
        handle: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointBackgroundShell {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub started_at_offset_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckpointShownScript {
    pub label: String,
    pub started_at_offset_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Checkpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AgentStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_fill_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_row_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_error_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<TurnPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<BTreeMap<String, u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_repeat: Option<CheckpointToolRepeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) current_tool: Option<CheckpointTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) permission_tool: Option<CheckpointTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) plan_body: Option<CheckpointPlanBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacting: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::agents::LivePermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_end_reason: Option<crate::agents::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor_end_reason: Option<crate::agents::SessionEndReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_retry: Option<crate::agents::RequestRetry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_offset_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registered_at_offset_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported_context_window: Option<CheckpointReportedContextWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_scale: Option<CheckpointCompactionScale>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_compaction_estimate: Option<CheckpointPostCompactionEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_fresh_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_usage: Option<CheckpointSessionUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_cache_hit_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_elapsed: Option<CheckpointSessionElapsed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_lines_changed: Option<CheckpointSessionLinesChanged>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_clock: Option<CheckpointPromptCacheClock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_plan: Option<CheckpointAccountPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_metered: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_login: Option<CheckpointAccountLogin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_windows: Option<Vec<CheckpointAccountWindow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_extra_credits: Option<CheckpointAccountExtraCredits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_capacity: Option<CheckpointAccountCapacity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_entitlement: Option<CheckpointAccountEntitlement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key_ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_effort: Option<CheckpointHistoryEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_messages: Option<Vec<CheckpointHistoryMessage>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_outside_rimz: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_stats: Option<CheckpointHistorySpend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_workspace_stats: Option<CheckpointHistorySpend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_models: Option<BTreeMap<String, CheckpointHistoryModel>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_providers: Option<BTreeMap<String, CheckpointHistoryProvider>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_fast_pricing: Option<CheckpointHistoryFastPricing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_spend_dedup: Option<CheckpointHistorySpendDedup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_subagent_spend: Option<CheckpointHistorySubagentSpend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_ask: Option<CheckpointOpenAsk>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_ask_event: Option<CheckpointOpenAskEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retired_ask_ordinal: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed_asks: Option<Vec<CheckpointListedAsk>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_detail_present: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_questions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_asks: Option<Vec<CheckpointQueuedAsk>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_answers: Option<Vec<CheckpointRecordedAnswer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_settled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_trust: Option<CheckpointFolderTrust>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook_trust: Option<CheckpointHookTrust>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_agents: Option<Vec<CheckpointSubAgent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_heading: Option<CheckpointSubAgentHeading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_turn_dedup: Option<CheckpointSubagentTurnDedup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_tool_calls: Option<BTreeMap<String, u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegated_wait: Option<CheckpointDelegatedWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_left_parked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_shells: Option<Vec<CheckpointBackgroundShell>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_shell_removed_by_report: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_scripts: Option<Vec<CheckpointShownScript>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yielding_scripts: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_native_children: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_interrupted: Option<bool>,
}

impl Checkpoint {
    pub(crate) fn has_assertion(&self) -> bool {
        *self
            != Self {
                offset_ms: self.offset_ms,
                ..Self::default()
            }
    }

    pub(crate) fn has_account_assertion(&self) -> bool {
        self.account_id.is_some()
            || self.account_plan.is_some()
            || self.account_metered.is_some()
            || self.account_login.is_some()
            || self.account_windows.is_some()
            || self.account_extra_credits.is_some()
            || self.account_capacity.is_some()
            || self.account_entitlement.is_some()
            || self.account_key_ordinal.is_some()
    }

    pub(crate) fn has_cache_clock_assertion(&self) -> bool {
        self.prompt_cache_clock.is_some()
    }

    pub(crate) fn has_history_assertion(&self) -> bool {
        self.history_effort.is_some()
            || self.history_transcript_path.is_some()
            || self.history_messages.is_some()
            || self.has_history_walk_assertion()
    }

    pub(crate) fn has_history_walk_assertion(&self) -> bool {
        self.history_outside_rimz.is_some()
            || self.history_stats.is_some()
            || self.history_workspace_stats.is_some()
            || self.history_models.is_some()
            || self.history_providers.is_some()
            || self.history_fast_pricing.is_some()
            || self.history_spend_dedup.is_some()
            || self.history_subagent_spend.is_some()
            || self.subagent_turn_dedup.is_some()
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SampleErr {
    #[error("invalid sample: {0}")]
    Invalid(String),
    #[error("{path}: {reason}")]
    File { path: PathBuf, reason: String },
}

impl Sample {
    pub(crate) fn step_timestamp(&self, offset_ms: u32) -> Timestamp {
        self.clock_epoch + SignedDuration::from_millis(i64::from(offset_ms))
    }

    #[cfg(test)]
    pub(crate) fn statusline_at(&self, offset_ms: u32) -> Option<&Value> {
        self.steps.iter().find_map(|step| match step {
            Step::Input(InputStep {
                offset_ms: at,
                channel: ChannelInput::Statusline { payload },
            }) if *at == offset_ms => Some(payload),
            _ => None,
        })
    }
}

pub(crate) fn corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/samples")
}

pub(crate) fn replay_prices_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support-report/prices.json")
}

pub(super) fn newest_by_semver<T>(
    items: impl IntoIterator<Item = T>,
    mut version_of: impl FnMut(&T) -> &str,
) -> Option<T> {
    items.into_iter().max_by_key(|item| {
        // `validate_sample` admits only semver versions, so the parse cannot fail.
        semver::Version::parse(version_of(item)).expect("sample versions are semver")
    })
}

pub(crate) fn parse_sample(raw: &str) -> Result<Sample, SampleErr> {
    let sample: Sample =
        serde_json::from_str(raw).map_err(|err| SampleErr::Invalid(err.to_string()))?;
    validate_sample(&sample)?;
    Ok(sample)
}

pub(crate) fn load_sample(path: &Path) -> Result<Sample, SampleErr> {
    let raw = fs::read_to_string(path).map_err(|err| file_err(path, err))?;
    parse_sample(&raw).map_err(|err| file_err(path, err))
}

pub(crate) fn corpus() -> Result<Vec<LoadedSample>, SampleErr> {
    corpus_from(&corpus_dir())
}

pub(crate) fn corpus_from(root: &Path) -> Result<Vec<LoadedSample>, SampleErr> {
    let mut files = Vec::new();
    collect_files(root, &mut files)?;
    load_checked_files(root, files)
}

pub(crate) fn corpus_adapter_from(
    root: &Path,
    adapter: &str,
) -> Result<Vec<LoadedSample>, SampleErr> {
    let adapter_dir = root.join(adapter);
    match fs::metadata(&adapter_dir) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(file_err(&adapter_dir, err)),
    }
    let mut files = Vec::new();
    collect_files(&adapter_dir, &mut files)?;
    load_checked_files(root, files)
}

fn load_checked_files(
    root: &Path,
    mut files: Vec<PathBuf>,
) -> Result<Vec<LoadedSample>, SampleErr> {
    files.sort();

    let mut loaded = Vec::with_capacity(files.len());
    for path in files {
        let (dir_adapter, dir_version, file_scenario) = expected_key(root, &path)?;
        let sample = load_sample(&path)?;
        if (
            sample.adapter.as_str(),
            sample.version.as_str(),
            sample.scenario.as_str(),
        ) != (
            dir_adapter.as_str(),
            dir_version.as_str(),
            file_scenario.as_str(),
        ) {
            return Err(file_err(
                &path,
                format!(
                    "metadata ({}/{}/{}) does not match path ({dir_adapter}/{dir_version}/{file_scenario})",
                    sample.adapter, sample.version, sample.scenario
                ),
            ));
        }
        loaded.push(LoadedSample { path, sample });
    }
    Ok(loaded)
}

pub(crate) fn resolve_sample_tokens_str(
    text: &str,
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> String {
    let pairs = sample_token_roots(provider_home, fake_home, workspace);
    replace_sample_tokens_str(text, &pairs)
}

fn sample_token_roots(
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> [(String, &'static str); 3] {
    let clean = |path: &Path| path.to_string_lossy().trim_end_matches('/').to_owned();
    [
        (clean(provider_home), PROVIDER_HOME_TOKEN),
        (clean(fake_home), HOME_TOKEN),
        (clean(workspace), WORKSPACE_TOKEN),
    ]
}

fn restore_token_pairs(
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> Vec<(String, &'static str)> {
    let mut pairs = Vec::new();
    for (path, token) in [
        (provider_home, PROVIDER_HOME_TOKEN),
        (fake_home, HOME_TOKEN),
        (workspace, WORKSPACE_TOKEN),
    ] {
        let raw = path.to_string_lossy().trim_end_matches('/').to_owned();
        if !raw.is_empty() {
            pairs.push((raw.clone(), token));
        }
        if let Ok(canon) = fs::canonicalize(path) {
            let canon = canon.to_string_lossy().trim_end_matches('/').to_owned();
            if !canon.is_empty() && canon != raw {
                pairs.push((canon, token));
            }
        }
    }
    pairs.sort_by_key(|(root, _)| std::cmp::Reverse(root.len()));
    pairs
}

fn replace_sample_tokens_str(text: &str, pairs: &[(String, &'static str)]) -> String {
    if !pairs.iter().any(|(_, token)| text.contains(token)) {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    for (root, token) in pairs {
        out = out.replace(token, root);
    }
    out
}

fn restore_sample_tokens_str(text: &str, pairs: &[(String, &'static str)]) -> String {
    if !pairs.iter().any(|(root, _)| text.contains(root.as_str())) {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    for (root, token) in pairs {
        out = out.replace(root.as_str(), token);
    }
    out
}

pub(crate) fn resolve_sample_tokens(
    value: &Value,
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> Value {
    let pairs = sample_token_roots(provider_home, fake_home, workspace);
    map_json_strings(value, &|text| replace_sample_tokens_str(text, &pairs))
}

pub(crate) fn restore_sample_tokens(
    value: &Value,
    provider_home: &Path,
    fake_home: &Path,
    workspace: &Path,
) -> Value {
    let pairs = restore_token_pairs(provider_home, fake_home, workspace);
    map_json_strings(value, &|text| restore_sample_tokens_str(text, &pairs))
}

fn map_json_strings(value: &Value, transform: &impl Fn(&str) -> String) -> Value {
    match value {
        Value::String(text) => Value::String(transform(text)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| map_json_strings(item, transform))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (transform(k), map_json_strings(v, transform)))
                .collect(),
        ),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

fn path_is_under_dir(rel: &Path, dir: &str) -> bool {
    let mut normal = rel.components().filter_map(|component| match component {
        Component::Normal(part) => Some(part),
        _ => None,
    });
    normal.next() == Some(std::ffi::OsStr::new(dir)) && normal.next().is_some()
}

pub(in crate::agents) fn populate_sqlite_connection(
    conn: &rusqlite::Connection,
    tables: &BTreeMap<String, SqliteTable>,
    roots: Option<(&Path, &Path, &Path)>,
) -> Result<(), String> {
    conn.execute_batch("PRAGMA foreign_keys = OFF;")
        .map_err(|err| format!("disabling sqlite foreign keys: {err}"))?;
    let tx = conn
        .unchecked_transaction()
        .map_err(|err| format!("starting sqlite build transaction: {err}"))?;
    for (table_name, table) in tables {
        if table_name.trim().is_empty() || table_name.contains('\0') {
            return Err(format!("invalid sqlite table name `{table_name}`"));
        }
        if table.ddl.trim().is_empty() || table.ddl.contains('\0') {
            return Err(format!("sqlite table `{table_name}` ddl must not be empty"));
        }
        let existed: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table_name.as_str()],
                |row| row.get(0),
            )
            .map_err(|err| format!("checking sqlite table `{table_name}`: {err}"))?;
        if existed {
            return Err(format!(
                "sqlite table `{table_name}` already exists before its ddl"
            ));
        }
        tx.execute(&table.ddl, [])
            .map_err(|err| format!("executing sqlite ddl for table `{table_name}`: {err}"))?;
        let created: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
                [table_name.as_str()],
                |row| row.get(0),
            )
            .map_err(|err| format!("verifying sqlite table `{table_name}`: {err}"))?;
        if !created {
            return Err(format!(
                "sqlite ddl for `{table_name}` did not create table `{table_name}`"
            ));
        }
        let quoted_table = quote_sqlite_ident(table_name);
        for (row_index, row) in table.rows.iter().enumerate() {
            if row.is_empty() {
                let sql = format!("INSERT INTO {quoted_table} DEFAULT VALUES");
                tx.execute(&sql, []).map_err(|err| {
                    format!(
                        "inserting empty row {row_index} into sqlite table `{table_name}`: {err}"
                    )
                })?;
                continue;
            }
            let mut columns = Vec::with_capacity(row.len());
            let mut values = Vec::with_capacity(row.len());
            for (col, val) in row {
                if col.trim().is_empty() || col.contains('\0') {
                    return Err(format!(
                        "sqlite table `{table_name}` row {row_index}: invalid column name `{col}`"
                    ));
                }
                let sql_val = json_value_to_sql(val, roots).map_err(|reason| {
                    format!("sqlite table `{table_name}` row {row_index} column `{col}`: {reason}")
                })?;
                if col.eq_ignore_ascii_case("rowid")
                    && !matches!(sql_val, rusqlite::types::Value::Integer(_))
                {
                    return Err(format!(
                        "sqlite table `{table_name}` row {row_index}: `rowid` must be a signed 64-bit integer"
                    ));
                }
                columns.push(quote_sqlite_ident(col));
                values.push(sql_val);
            }
            let placeholders = (1..=columns.len())
                .map(|idx| format!("?{idx}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "INSERT INTO {quoted_table} ({}) VALUES ({placeholders})",
                columns.join(", ")
            );
            let mut stmt = tx.prepare_cached(&sql).map_err(|err| {
                format!("preparing insert for sqlite table `{table_name}` row {row_index}: {err}")
            })?;
            stmt.execute(rusqlite::params_from_iter(values.iter()))
                .map_err(|err| {
                    format!("inserting row {row_index} into sqlite table `{table_name}`: {err}")
                })?;
        }
    }
    tx.commit()
        .map_err(|err| format!("committing sqlite build transaction: {err}"))
}

fn quote_sqlite_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn json_value_to_sql(
    value: &Value,
    roots: Option<(&Path, &Path, &Path)>,
) -> Result<rusqlite::types::Value, String> {
    match value {
        Value::Null => Ok(rusqlite::types::Value::Null),
        Value::Bool(flag) => Err(format!(
            "boolean value `{flag}` is not supported in sqlite rows; use integer `0` or `1`"
        )),
        Value::Number(num) => {
            if let Some(int) = num.as_i64() {
                Ok(rusqlite::types::Value::Integer(int))
            } else if let Some(uint) = num.as_u64() {
                Err(format!(
                    "unsigned integer `{uint}` exceeds SQLite signed 64-bit integer range"
                ))
            } else if let Some(float) = num.as_f64().filter(|value| value.is_finite()) {
                Ok(rusqlite::types::Value::Real(float))
            } else {
                Err(format!("unsupported numeric value `{num}` in sqlite row"))
            }
        }
        Value::String(text) => {
            let resolved = match roots {
                Some((provider_home, fake_home, workspace)) => {
                    resolve_sample_tokens_str(text, provider_home, fake_home, workspace)
                }
                None => text.clone(),
            };
            Ok(rusqlite::types::Value::Text(resolved))
        }
        Value::Array(_) | Value::Object(_) => {
            let compact = match roots {
                Some((provider_home, fake_home, workspace)) => {
                    let resolved =
                        resolve_sample_tokens(value, provider_home, fake_home, workspace);
                    serde_json::to_string(&resolved)
                }
                None => serde_json::to_string(value),
            }
            .map_err(|err| format!("serializing nested JSON sqlite cell: {err}"))?;
            Ok(rusqlite::types::Value::Text(compact))
        }
    }
}

pub(crate) fn validate_relative_provider_path(relative_path: &str) -> Result<&Path, String> {
    let rel = Path::new(relative_path);
    let mut has_normal = false;
    if relative_path.trim().is_empty()
        || rel.is_absolute()
        || rel.components().any(|component| match component {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => true,
            Component::Normal(_) => {
                has_normal = true;
                false
            }
            Component::CurDir => false,
        })
        || !has_normal
    {
        return Err(format!(
            "staged file path `{relative_path}` must stay relative to provider home"
        ));
    }
    Ok(rel.strip_prefix(".").unwrap_or(rel))
}

const PROVIDER_FILE_PATH_FIELDS: [&str; 3] =
    ["transcript_path", "transcriptPath", MAY_NAME_UNSTAGED_FILE];

const MAY_NAME_UNSTAGED_FILE: &str = "agent_transcript_path";

pub(super) fn validate_sample(sample: &Sample) -> Result<(), SampleErr> {
    for (field, value) in [
        ("adapter", sample.adapter.as_str()),
        ("version", sample.version.as_str()),
        ("scenario", sample.scenario.as_str()),
        ("citation", sample.citation.as_str()),
    ] {
        if value.trim().is_empty() {
            return Err(SampleErr::Invalid(format!("`{field}` must not be empty")));
        }
    }
    if semver::Version::parse(&sample.version).is_err() {
        return Err(SampleErr::Invalid(format!(
            "`version` must be a semver release such as `1.5.14`, got `{}`",
            sample.version
        )));
    }
    if !Path::new(&sample.workspace).is_absolute() {
        return Err(SampleErr::Invalid(format!(
            "`workspace` must be an absolute path, got `{}`",
            sample.workspace
        )));
    }
    if !BUILTINS.iter().any(|def| def.spec().kind == sample.adapter) {
        return Err(SampleErr::Invalid(format!(
            "unknown built-in adapter kind `{}`",
            sample.adapter
        )));
    }
    if let Some(stamp) = &sample.trim_stamp
        && (stamp.len() != TRIM_STAMP_LEN
            || !stamp
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
    {
        return Err(SampleErr::Invalid(format!(
            "trim_stamp must be {TRIM_STAMP_LEN} lowercase hex characters, got `{stamp}`"
        )));
    }

    let mut materialized = BTreeSet::new();
    let mut referenced = Vec::new();
    let mut prev_offset: Option<u32> = None;
    let mut has_input = false;
    let mut has_checkpoint = false;

    for (index, step) in sample.steps.iter().enumerate() {
        match step {
            Step::Input(input) => {
                has_input = true;
                if let Some(prev) = prev_offset
                    && input.offset_ms < prev
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: offset_ms ({}) must be >= previous ({prev})",
                        input.offset_ms
                    )));
                }
                prev_offset = Some(input.offset_ms);
                match &input.channel {
                    ChannelInput::Hook { payload, .. }
                    | ChannelInput::Statusline { payload }
                    | ChannelInput::Mod { payload } => {
                        for field in PROVIDER_FILE_PATH_FIELDS {
                            let Some(raw) = payload.get(field).and_then(Value::as_str) else {
                                continue;
                            };
                            if let Some(rest) = raw.strip_prefix(PROVIDER_HOME_TOKEN) {
                                let rel = rest.strip_prefix('/').ok_or_else(|| {
                                    SampleErr::Invalid(format!(
                                        "step {index}: `{field}` placeholder must be followed by `/`"
                                    ))
                                })?;
                                let rel =
                                    validate_relative_provider_path(rel).map_err(|reason| {
                                        SampleErr::Invalid(format!(
                                            "step {index}: `{field}` {reason}"
                                        ))
                                    })?;
                                if field != MAY_NAME_UNSTAGED_FILE {
                                    referenced.push((index, field, rel));
                                }
                            } else if Path::new(raw.trim()).is_absolute() {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: `{field}` must use `{PROVIDER_HOME_TOKEN}/` instead of an absolute path"
                                )));
                            }
                        }
                    }
                    ChannelInput::Transcript { path, rows }
                    | ChannelInput::SessionFile { path, rows } => {
                        let rel = validate_relative_provider_path(path).map_err(|reason| {
                            SampleErr::Invalid(format!("step {index}: {reason}"))
                        })?;
                        for (row_index, row) in rows.iter().enumerate() {
                            let Some(raw) = row.get("parentSession").and_then(Value::as_str) else {
                                continue;
                            };
                            if let Some(rest) = raw.strip_prefix(PROVIDER_HOME_TOKEN) {
                                let rel = rest.strip_prefix('/').ok_or_else(|| {
                                    SampleErr::Invalid(format!(
                                        "step {index}: row {row_index}: `parentSession` placeholder must be followed by `/`"
                                    ))
                                })?;
                                validate_relative_provider_path(rel).map_err(|reason| {
                                    SampleErr::Invalid(format!(
                                        "step {index}: row {row_index}: `parentSession` {reason}"
                                    ))
                                })?;
                            } else if sample.adapter == "pi" {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: row {row_index}: `parentSession` must be under `{PROVIDER_HOME_TOKEN}/`, got `{raw}`"
                                )));
                            } else if Path::new(raw.trim()).is_absolute() {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: row {row_index}: `parentSession` must use `{PROVIDER_HOME_TOKEN}/` instead of an absolute path"
                                )));
                            }
                        }
                        materialized.insert(rel);
                    }
                    ChannelInput::File { root, path, .. } => {
                        let rel = validate_relative_provider_path(path).map_err(|reason| {
                            SampleErr::Invalid(format!("step {index}: {reason}"))
                        })?;
                        if *root == FileRoot::ProviderHome {
                            if sample.adapter == "pi" && path_is_under_dir(rel, "sessions") {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: Pi `file` step `{path}` under `sessions/` is rejected; use `session_file` or `transcript` so `parentSession` validation runs"
                                )));
                            }
                            materialized.insert(rel);
                        }
                    }
                    ChannelInput::Sqlite { root, path, tables } => {
                        let rel = validate_relative_provider_path(path).map_err(|reason| {
                            SampleErr::Invalid(format!("step {index}: {reason}"))
                        })?;
                        if *root == FileRoot::ProviderHome {
                            if sample.adapter == "pi" && path_is_under_dir(rel, "sessions") {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: Pi `sqlite` step `{path}` under `sessions/` is rejected; use `session_file` or `transcript` so `parentSession` validation runs"
                                )));
                            }
                            materialized.insert(rel);
                        }
                        let conn = rusqlite::Connection::open_in_memory().map_err(|err| {
                            SampleErr::Invalid(format!(
                                "step {index}: opening in-memory sqlite validator: {err}"
                            ))
                        })?;
                        populate_sqlite_connection(&conn, tables, None).map_err(|reason| {
                            SampleErr::Invalid(format!("step {index}: {reason}"))
                        })?;
                    }
                    ChannelInput::ProbeResponse { response } => match response {
                        CapturedProbe::Subprocess {
                            program, exit_code, ..
                        } => {
                            if program.trim().is_empty() {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `program` must not be empty"
                                )));
                            }
                            if program.contains('/') || program.contains('\\') {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `program` must be a bare executable name, got `{program}`"
                                )));
                            }
                            if !(0..=255).contains(exit_code) {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `exit_code` must be in 0..=255, got {exit_code}"
                                )));
                            }
                        }
                        CapturedProbe::Http { url, status, .. } => {
                            let valid_url = url::Url::parse(url).is_ok_and(|parsed| {
                                matches!(parsed.scheme(), "http" | "https") && parsed.has_host()
                            });
                            if !valid_url {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `url` must be a valid http(s) URL, got `{url}`"
                                )));
                            }
                            if !(100..=599).contains(status) {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: probe_response `status` must be in 100..=599, got {status}"
                                )));
                            }
                        }
                    },
                }
            }
            Step::Checkpoint(checkpoint) => {
                has_checkpoint = true;
                if let Some(offset_ms) = checkpoint.offset_ms {
                    if let Some(prev) = prev_offset
                        && offset_ms < prev
                    {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: offset_ms ({offset_ms}) must be >= previous ({prev})"
                        )));
                    }
                    prev_offset = Some(offset_ms);
                }
                if !checkpoint.has_assertion() {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint must assert at least one field"
                    )));
                }
                if let Some(pct) = checkpoint.context_fill_pct {
                    if pct == 0 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `context_fill_pct` must be nonzero (0% is reachable without a usage report)"
                        )));
                    }
                    if pct > 100 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `context_fill_pct` must be <= 100, got {pct}"
                        )));
                    }
                }
                if let Some(scale) = &checkpoint.compaction_scale {
                    if scale.percent > 100 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `compaction_scale.percent` must be <= 100, got {}",
                            scale.percent
                        )));
                    }
                    if scale.window_percent > 100 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `compaction_scale.window_percent` must be <= 100, got {}",
                            scale.window_percent
                        )));
                    }
                    if let Some(bps) = scale.precise_percent_bps
                        && bps > 10_000
                    {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `compaction_scale.precise_percent_bps` must be <= 10000, got {bps}"
                        )));
                    }
                    if let Some(bps) = scale.window_precise_percent_bps
                        && bps > 10_000
                    {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `compaction_scale.window_precise_percent_bps` must be <= 10000, got {bps}"
                        )));
                    }
                }
                if let Some(estimate) = &checkpoint.post_compaction_estimate
                    && estimate.estimated_percent_bps > 10_000
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `post_compaction_estimate.estimated_percent_bps` must be <= 10000, got {}",
                        estimate.estimated_percent_bps
                    )));
                }
                if let Some(pct) = checkpoint.session_cache_hit_pct
                    && pct > 100
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `session_cache_hit_pct` must be <= 100, got {pct}"
                    )));
                }
                if let Some(row_id) = checkpoint.row_id.as_deref() {
                    if row_id.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `row_id` must not be empty"
                        )));
                    }
                    if AgentSessionId::from(row_id).is_provisional() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `row_id` must be non-provisional, got `{row_id}`"
                        )));
                    }
                }
                for (field, value) in [
                    ("pane_id", checkpoint.pane_id.as_deref()),
                    ("first_prompt", checkpoint.first_prompt.as_deref()),
                    ("prompt", checkpoint.prompt.as_deref()),
                    (
                        "activity_description",
                        checkpoint.activity_description.as_deref(),
                    ),
                    ("turn_error_label", checkpoint.turn_error_label.as_deref()),
                    ("model", checkpoint.model.as_deref()),
                    ("effort", checkpoint.effort.as_deref()),
                    ("account_id", checkpoint.account_id.as_deref()),
                ] {
                    if value.is_some_and(|text| text.trim().is_empty()) {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `{field}` must not be empty"
                        )));
                    }
                }
                if let Some(plan) = &checkpoint.account_plan {
                    for (field, value) in [
                        ("account_plan.tier", Some(plan.tier.as_str())),
                        ("account_plan.label", Some(plan.label.as_str())),
                        ("account_plan.name", plan.name.as_deref()),
                    ] {
                        if value.is_some_and(|text| text.trim().is_empty()) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(windows) = &checkpoint.account_windows {
                    let mut selectors = BTreeSet::new();
                    for (window_index, window) in windows.iter().enumerate() {
                        if let Some(pct) = window.used_percentage
                            && pct > 100
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `account_windows[{window_index}].used_percentage` must be <= 100, got {pct}"
                            )));
                        }
                        if window
                            .scope
                            .as_ref()
                            .is_some_and(|scope| scope.id.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `account_windows[{window_index}].scope.id` must not be empty"
                            )));
                        }
                        if window
                            .scope
                            .as_ref()
                            .is_some_and(|scope| scope.label.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `account_windows[{window_index}].scope.label` must not be empty"
                            )));
                        }
                        if !selectors.insert((
                            window.duration_mins,
                            window.scope.as_ref().map(|scope| scope.id.as_str()),
                        )) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: duplicate `account_windows` selector ({:?}, {:?})",
                                window.duration_mins,
                                window.scope.as_ref().map(|scope| scope.id.as_str())
                            )));
                        }
                    }
                }
                if let Some(capacity) = &checkpoint.account_capacity {
                    for (field, value) in [
                        ("account_capacity.key", capacity.key.as_str()),
                        ("account_capacity.unit", capacity.unit.as_str()),
                    ] {
                        if value.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}` must not be empty"
                            )));
                        }
                    }
                }
                if checkpoint.account_key_ordinal == Some(0) {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `account_key_ordinal` must be >= 1"
                    )));
                }
                if let Some(repeat) = &checkpoint.tool_repeat {
                    if repeat.tool.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `tool_repeat.tool` must not be empty"
                        )));
                    }
                    if repeat.count == 0 {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `tool_repeat.count` must be nonzero"
                        )));
                    }
                }
                for (field, tool) in [
                    ("current_tool", &checkpoint.current_tool),
                    ("permission_tool", &checkpoint.permission_tool),
                ] {
                    if let Some(CheckpointTool::Present { name, target }) = tool {
                        if name.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}.name` must not be empty"
                            )));
                        }
                        if target
                            .as_deref()
                            .is_some_and(|value| value.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}.target` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(CheckpointPlanBody::Present { excerpt }) = &checkpoint.plan_body {
                    if excerpt.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `plan_body.excerpt` must not be empty"
                        )));
                    }
                    if excerpt.chars().count() > crate::agents::question::PLAN_EXCERPT_CHARS {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `plan_body.excerpt` exceeds {} chars",
                            crate::agents::question::PLAN_EXCERPT_CHARS
                        )));
                    }
                }
                if let Some(path) = checkpoint.history_transcript_path.as_deref() {
                    validate_relative_provider_path(path).map_err(|reason| {
                        SampleErr::Invalid(format!(
                            "step {index}: checkpoint `history_transcript_path`: {reason}"
                        ))
                    })?;
                }
                for (field, spend) in [
                    ("history_stats", checkpoint.history_stats.as_ref()),
                    (
                        "history_workspace_stats",
                        checkpoint.history_workspace_stats.as_ref(),
                    ),
                ] {
                    if let Some(spend) = spend {
                        if let Some(pct) = spend.cache_hit_pct
                            && pct > 100
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}.cache_hit_pct` must be <= 100, got {pct}"
                            )));
                        }
                        if spend.tools.keys().any(|tool| tool.trim().is_empty()) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `{field}.tools` must not contain an empty tool name"
                            )));
                        }
                    }
                }
                if let Some(models) = &checkpoint.history_models {
                    for (model, row) in models {
                        if row.tools.keys().any(|tool| tool.trim().is_empty()) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `history_models[{model}].tools` must not contain an empty tool name"
                            )));
                        }
                    }
                }
                if let Some(providers) = &checkpoint.history_providers {
                    for (kind, row) in providers {
                        if kind.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `history_providers` must not contain an empty provider kind"
                            )));
                        }
                        if row.tools.keys().any(|tool| tool.trim().is_empty()) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `history_providers[{kind}].tools` must not contain an empty tool name"
                            )));
                        }
                    }
                }
                if let Some(CheckpointOpenAsk::Present { ordinal: 0, .. }) = &checkpoint.open_ask {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `open_ask.ordinal` must be >= 1"
                    )));
                }
                if checkpoint.retired_ask_ordinal == Some(0) {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `retired_ask_ordinal` must be >= 1"
                    )));
                }
                if checkpoint.retired_ask_ordinal.is_some()
                    && !checkpoint
                        .open_ask_event
                        .is_some_and(CheckpointOpenAskEvent::is_retired)
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `retired_ask_ordinal` needs a retired `open_ask_event`"
                    )));
                }
                if let Some(listed) = &checkpoint.listed_asks {
                    for ask in listed {
                        if let CheckpointAskOwner::Child { child_id } = &ask.owner
                            && child_id.trim().is_empty()
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `listed_asks[].owner.child_id` must not be empty"
                            )));
                        }
                        if ask.ordinal == 0 {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `listed_asks[].ordinal` must be >= 1"
                            )));
                        }
                        if ask
                            .detail
                            .as_deref()
                            .is_some_and(|text| text.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `listed_asks[].detail` must not be empty"
                            )));
                        }
                        if ask
                            .context
                            .as_deref()
                            .is_some_and(|text| text.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `listed_asks[].context` must not be empty"
                            )));
                        }
                        if let Some(questions) = &ask.questions {
                            for question in questions {
                                if question.question.trim().is_empty() {
                                    return Err(SampleErr::Invalid(format!(
                                        "step {index}: checkpoint `listed_asks[].questions[].question` must not be empty"
                                    )));
                                }
                                for option in &question.options {
                                    if option.label.trim().is_empty() {
                                        return Err(SampleErr::Invalid(format!(
                                            "step {index}: checkpoint `listed_asks[].questions[].options[].label` must not be empty"
                                        )));
                                    }
                                    if option
                                        .description
                                        .as_deref()
                                        .is_some_and(|text| text.trim().is_empty())
                                    {
                                        return Err(SampleErr::Invalid(format!(
                                            "step {index}: checkpoint `listed_asks[].questions[].options[].description` must not be empty"
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(queued) = &checkpoint.queued_asks {
                    for ask in queued {
                        if ask.ordinal == 0 {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `queued_asks[].ordinal` must be >= 1"
                            )));
                        }
                        if ask.detail.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `queued_asks[].detail` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(recorded) = &checkpoint.recorded_answers {
                    for entry in recorded {
                        if entry.ask_ordinal == 0 {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `recorded_answers[].ask_ordinal` must be >= 1"
                            )));
                        }
                        if entry.answers.is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `recorded_answers[].answers` must not be empty"
                            )));
                        }
                        for answer in &entry.answers {
                            if answer
                                .question
                                .as_deref()
                                .is_some_and(|text| text.trim().is_empty())
                            {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: checkpoint `recorded_answers[].answers[].question` must not be empty"
                                )));
                            }
                            if answer.chosen.iter().any(|choice| choice.trim().is_empty()) {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: checkpoint `recorded_answers[].answers[].chosen[]` must not be empty"
                                )));
                            }
                            if answer
                                .note
                                .as_deref()
                                .is_some_and(|text| text.trim().is_empty())
                            {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: checkpoint `recorded_answers[].answers[].note` must not be empty"
                                )));
                            }
                        }
                    }
                }
                if let Some(
                    CheckpointFolderTrust::Restricted { answer_location }
                    | CheckpointFolderTrust::Undecided { answer_location },
                ) = &checkpoint.folder_trust
                    && answer_location.trim().is_empty()
                {
                    return Err(SampleErr::Invalid(format!(
                        "step {index}: checkpoint `folder_trust.answer_location` must not be empty"
                    )));
                }
                if let Some(CheckpointHookTrust::HooksUntrusted { hooks, fix, choice }) =
                    &checkpoint.hook_trust
                {
                    if hooks.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `hook_trust.hooks` must not be empty"
                        )));
                    }
                    if fix.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `hook_trust.fix` must not be empty"
                        )));
                    }
                    if choice.as_deref().is_some_and(|text| text.trim().is_empty()) {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `hook_trust.choice` must not be empty"
                        )));
                    }
                }
                if let Some(sub_agents) = &checkpoint.sub_agents {
                    for child in sub_agents {
                        if child.id.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `sub_agents[].id` must not be empty"
                            )));
                        }
                        if child.name.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `sub_agents[].name` must not be empty"
                            )));
                        }
                        for (field, value) in [
                            ("sub_agents[].description", child.description.as_deref()),
                            ("sub_agents[].model", child.model.as_deref()),
                            ("sub_agents[].effort", child.effort.as_deref()),
                        ] {
                            if value.is_some_and(|text| text.trim().is_empty()) {
                                return Err(SampleErr::Invalid(format!(
                                    "step {index}: checkpoint `{field}` must not be empty"
                                )));
                            }
                        }
                        if child.tokens.is_some_and(|tokens| tokens.count() == 0) {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `sub_agents[].tokens.count` must be nonzero"
                            )));
                        }
                    }
                }
                if let Some(calls) = &checkpoint.child_tool_calls {
                    for (tool, &count) in calls {
                        if tool.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `child_tool_calls` tool name must not be empty"
                            )));
                        }
                        if count == 0 {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `child_tool_calls[{tool}]` must be nonzero"
                            )));
                        }
                    }
                }
                if let Some(CheckpointDelegatedWait::Present {
                    child_id,
                    handle,
                    detail,
                }) = &checkpoint.delegated_wait
                {
                    if child_id.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `delegated_wait.child_id` must not be empty"
                        )));
                    }
                    if handle.trim().is_empty() {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `delegated_wait.handle` must not be empty"
                        )));
                    }
                    if detail.as_deref().is_some_and(|text| text.trim().is_empty()) {
                        return Err(SampleErr::Invalid(format!(
                            "step {index}: checkpoint `delegated_wait.detail` must not be empty"
                        )));
                    }
                }
                if let Some(shells) = &checkpoint.background_shells {
                    for shell in shells {
                        if shell
                            .label
                            .as_deref()
                            .is_some_and(|text| text.trim().is_empty())
                        {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `background_shells[].label` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(scripts) = &checkpoint.shown_scripts {
                    for script in scripts {
                        if script.label.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `shown_scripts[].label` must not be empty"
                            )));
                        }
                    }
                }
                if let Some(children) = &checkpoint.interrupted_native_children {
                    for child_id in children {
                        if child_id.trim().is_empty() {
                            return Err(SampleErr::Invalid(format!(
                                "step {index}: checkpoint `interrupted_native_children[]` must not be empty"
                            )));
                        }
                    }
                }
            }
        }
    }

    if !has_input {
        return Err(SampleErr::Invalid(
            "`steps` must contain at least one input".to_owned(),
        ));
    }
    if !has_checkpoint {
        return Err(SampleErr::Invalid(
            "`steps` must contain at least one checkpoint".to_owned(),
        ));
    }
    for (index, field, rel) in referenced {
        if !materialized.contains(rel) {
            return Err(SampleErr::Invalid(format!(
                "step {index}: `{field}` references `{}`, which no file step materializes",
                rel.display()
            )));
        }
    }
    if sample.adapter == "antigravity" && sample.provenance == Provenance::Captured {
        let mismatches = antigravity_step_count_mismatches(sample);
        let exempt = sample.version == "1.5.29"
            && ANTIGRAVITY_STEP_COUNT_EXEMPTIONS
                .iter()
                .any(|(scenario, _)| *scenario == sample.scenario);
        if exempt {
            if mismatches.is_empty() {
                return Err(SampleErr::Invalid(format!(
                    "exempt as {} but every PreInvocation matches; drop the exemption",
                    sample.scenario
                )));
            }
        } else if !mismatches.is_empty() {
            return Err(SampleErr::Invalid(mismatches.join("; ")));
        }
    }
    Ok(())
}

pub(super) const ANTIGRAVITY_STEP_COUNT_EXEMPTIONS: [(&str, &str); 3] = [
    (
        "conversation_rewind",
        "a rewind truncates the transcript, so the count drops below the rows already staged",
    ),
    (
        "same_pane_fork",
        "a fork counts the parent's steps while its own transcript starts empty",
    ),
    (
        "side_question",
        "a side conversation counts the main conversation's steps",
    ),
];

pub(super) fn antigravity_step_count_mismatches(sample: &Sample) -> Vec<String> {
    let mut staged: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    let mut mismatches = Vec::new();
    for (index, step) in sample.steps.iter().enumerate() {
        let Step::Input(input) = step else {
            continue;
        };
        match &input.channel {
            ChannelInput::Transcript { path, rows } => {
                let indexes = staged.entry(path.as_str()).or_default();
                indexes.extend(rows.iter().map(|row| {
                    row.get("step_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(u64::MAX)
                }));
            }
            ChannelInput::Hook { event, payload } if event == "PreInvocation" => {
                let transcript = payload
                    .get("transcriptPath")
                    .and_then(Value::as_str)
                    .and_then(|path| path.strip_prefix(PROVIDER_HOME_TOKEN))
                    .map(|path| path.trim_start_matches('/'));
                let expected = payload.get("initialNumSteps").and_then(Value::as_u64);
                let (Some(transcript), Some(expected)) = (transcript, expected) else {
                    mismatches.push(format!(
                        "step {index}: PreInvocation lacks a provider-home transcriptPath or initialNumSteps"
                    ));
                    continue;
                };
                let indexes = staged
                    .get(transcript)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                if !indexes.iter().copied().eq(0..expected) {
                    mismatches.push(format!(
                        "step {index}: initialNumSteps {expected}, staged step_index {indexes:?} in {transcript}"
                    ));
                }
            }
            _ => {}
        }
    }
    mismatches
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), SampleErr> {
    let entries = fs::read_dir(dir).map_err(|err| file_err(dir, err))?;
    for entry in entries {
        let entry = entry.map_err(|err| file_err(dir, err))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|err| file_err(&path, err))?;
        if file_type.is_dir() {
            collect_files(&path, out)?;
        } else if file_type.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn expected_key(root: &Path, path: &Path) -> Result<(String, String, String), SampleErr> {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let parts: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    if let [adapter, version, filename] = parts.as_slice()
        && let Some(scenario) = filename.strip_suffix(".json")
    {
        return Ok((
            adapter.as_ref().to_owned(),
            version.as_ref().to_owned(),
            scenario.to_owned(),
        ));
    }
    Err(file_err(
        path,
        "expected layout `<adapter>/<version>/<scenario>.json`",
    ))
}

fn file_err(path: &Path, reason: impl Display) -> SampleErr {
    SampleErr::File {
        path: path.to_path_buf(),
        reason: reason.to_string(),
    }
}

pub(in crate::agents) mod tests;
