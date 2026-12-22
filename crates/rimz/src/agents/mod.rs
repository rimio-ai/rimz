//! Provider-neutral agent catalog, domain types, and workflow services.
//!
//! [`AgentDefinition`] composes immutable [`AgentSpec`] facts with optional
//! caller-aligned capabilities. Private provider implementations parse native
//! inputs and return neutral results; CLI, sidebar, harness, and store callers
//! resolve definitions without importing provider modules. The registry joins
//! built-ins with validated process plugins.

pub mod account;
pub mod account_links;
mod action_report;
mod actions;
mod adapters;
mod agent_file;
mod answer;
pub mod attribution;
mod background_script;
mod background_shell;
pub mod capabilities;
#[cfg(test)]
pub(crate) mod conformance;
pub mod context;
pub mod credits;
pub mod definition;
mod delegated_account;
mod emblems;
pub mod empty_dir;
mod folder_trust;
mod headless;
pub(crate) mod hook_types;
mod identity;
mod jsonc;
mod launch_settings;
pub mod lifecycle;
mod local_session_cache;
mod locate;
pub mod login;
mod managed_env_list;
mod managed_json_hooks;
mod managed_source;
mod managed_statusline;
mod model_catalog;
pub mod model_display;
mod model_refusal;
#[cfg(test)]
pub(crate) use model_refusal::ModelRefusal;
pub(crate) use model_refusal::ModelRefusals;
mod observation;
mod open_ask;
pub mod pane_title;
mod park;
pub(crate) mod payload;
pub mod petname;
pub mod pricing;
mod provider_file;
mod question;
pub mod registry;
pub mod runtime_control;
#[cfg(test)]
pub(crate) mod samples;
pub mod session;
mod settings_json;
pub mod skill_links;
pub mod spending;
pub mod state;
#[cfg(test)]
mod support_catalog;
mod support_levels;
#[cfg(test)]
mod support_report;
#[cfg(test)]
pub(crate) mod testkit;
mod tools;
pub mod transcript;
pub(crate) mod transcript_fs;
pub mod turns;
pub mod version;
mod yaml_splice;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::pane::RuntimeOwnerKind;

#[doc(hidden)]
pub use account::provider_budget_gate;
pub use account::{
    AccountUsageIdentity, ManagedLaunchState, ProviderAccountBinding, ProviderCapacity,
    RateLimitCacheEntry, RateLimitsCache, WindowSpan,
};
pub use action_report::{
    ActionFamily, ActionSupport, ActionVariant, UnsupportedReason, action_report,
};
pub use actions::{
    ActionPlan, CompactContinuation, CompactGuidance, CompactMidTurn, CompactRecipe,
    CompactRequest, DeliverRequest,
};
use actions::{ActionRecipes, DeliverRecipes};
use agent_file::SiblingMigrator;
pub use agent_file::{
    AgentFile, AgentFileInput, AgentFileMaintenance, AgentFileRefusal, publish_agent_file,
};
pub use answer::{
    AnswerActions, AnswerErr, AnswerRequest, AnswerStep, OptionRef, PermissionDecision,
    PlanDecision, QuestionAnswer, QuestionAnswerErr, QuestionAnswers,
};
pub use background_script::{
    BACKGROUND_SCRIPT_SHOWN_AFTER, BackgroundScript, BackgroundScriptReport,
};
pub use background_shell::{BackgroundShell, BackgroundShellReport};
pub use capabilities::{ManualSkill, ProjectSkills};
pub use context::{
    AgentAccount, AgentContext, AgentCost, AgentCurrentUsage, AgentRateLimits, AgentSessionUsage,
    AgentTokenUsage, AgentTurnError, CacheHealth, CostCoverage, FieldPatch, LivePermissionMode,
    LocalContextPatch, LocalTokenPatch, ProviderAccountScope, RateLimitWindow,
    RateLimitWindowScope, RequestRetry, SessionContextInput, SubagentContext, SubagentUsageCursor,
    TurnErrorClass, TurnSettle, TurnSettleOutcome,
};
use context::{ContextObservation, ModReport, SessionContextRefresh};
use credits::HttpErrKind;
pub use credits::{
    AccountUsageProbe, AccountUsageSnapshot, Entitlement, ExtraCredits, RedeemEffect, ResetCredits,
    ResetGrant, WalletBalance,
};
pub use definition::{
    AgentDefinition, AgentSpec, CapabilityLevel, CardValue, ConcernCoverage, HookCoverage,
    IntegrationConcern, LocalSessionDiscovery, PermissionMode, PlanCapacitySource,
    ProviderPanelValue, ResolvedPlanCapacity, SamePaneSessionPolicy, SubAgentValue, Toggle,
    UserCapability, ValueClass, ValueState, Variant, resolve_plan_capacity, value_state_for_kind,
};
use definition::{
    AutoApproveSupport, CodeModeSwitch, FastSwitch, LaunchPermissionArgs, LaunchSpec,
    PresetMatchers, PromptStyle, SessionCommand, StaticPresetMatcher, TurnLifecycleReadiness,
    program_names_kind,
};
pub use delegated_account::expects_usage_reading;
pub use emblems::EmblemTint;
pub(crate) use emblems::{emblem_for, shipped_logo};
pub use folder_trust::{
    FolderTrust, FolderTrustErr, FolderTrustGap, FolderTrustPreview, FolderTrustRow,
    folder_trust_rows, grant_folder_trust,
};
pub use headless::HeadlessVerdict;
pub use hook_types::{
    HookOutput, HookReply, HookRouting, NativeAnswerContext, PROVIDER_PERMISSION_ASK_EVENT,
    PROVIDER_REST_EVENT,
};
use identity::{RootIdentity, SubagentIdentity, resolve_root_identity, resolve_subagent_identity};
use lifecycle::LifecycleState;
pub(crate) use lifecycle::step;
pub use lifecycle::{
    AskKind, CONDITION_CHECKPOINT, DELIVERY_CHECKPOINT, LIFECYCLE_EVENT_VERSION, LifecycleEvent,
    LifecycleSignal, LifecycleSignalKind, LifecycleTransition, SessionEndReason, SignalSet,
    SubagentOutcome, ToolEffect, TurnPhase,
};
pub use locate::locate_binary;
use locate::{
    agent_config_path, agent_config_path_in, probe_descriptor_version, read_optional_file,
};
pub use login::{
    AccountStatus, BirthLoginErr, LoginCatalog, LoginConfigErr, LoginSource, ProviderHomeLogin,
    ProviderLogin, RoomAccounts, RoomLoginErr, RoomLoginSet, ambient_env, provider_home_logins,
    resolve_room_accounts, room_account, room_accounts, session_login, session_login_env,
};
pub use managed_source::{
    CustomizationBudget, ManagedIntegration, ShippedMcpServer, ShippedMcpState,
};
pub use model_catalog::{
    DisplayTierSource, EffortAuthority, ModelCatalog, ModelEffort, ModelEntry,
};
pub use observation::{
    AgentLifecycleObservation, AgentUsageSummary, AnsweredQuestion, AskQueueEdit, Automation,
    LaunchParams, LaunchRecord, LaunchedBy, MiddlewareFieldChange, MiddlewareStamp,
    MiddlewareValue, QueuedQuestion, ReplayHarness, ReportTo, SessionOrigin, SpawnedSubagent,
    SubagentCorrelation, SubagentCorrelationInput, SubagentSpawnInput, TierPass, TierSkip,
    TierSkipReason, TierStamp, TierUnbuildable, WorkflowTier,
};
pub use open_ask::{AskRoute, OpenAskDetail, OpenAskReadErr, read_open_ask};
pub use park::{ModelHold, ParkDemotion};
use payload::{CONTROL_TAG_PREFIXES, optional_payload_string, stop_payload_errored};
pub use payload::{RimzBlock, SanitizedPrompt, peel_rimz_blocks};
pub(crate) use payload::{non_empty_trimmed, sanitize_user_prompt};
pub use pricing::PriceBook;
use pricing::TokenSplit;
pub(crate) use provider_file::create_empty_if_absent as create_empty_provider_file;
pub use registry::{
    AutoCompactEnforcer, Runtime, SoftCompactSkip, UnknownHarnessErr, all_definitions,
    auto_compact_enforcer, compact_command, compact_reminder, definition_by_kind, find_definition,
    find_runtime, known_kinds, plan_compact, plan_deliver, reminder_skip, resolve_harness,
    resolve_optional_harness, runtime_names, soft_compact_skip, spec_by_kind,
};
pub(crate) use registry::{
    ResumeProbe, resumed_session_id_for_root, resumed_session_id_from_cmdline,
    usage_limit_fallback_grace,
};
pub use spending::{HeadlineSpec, SpendTally, SpendWindow, SpendWindowMode};
pub(crate) use state::usable_description;
pub use state::{
    ATTENTION_AGE_CEILING_SECS, AgentCardRef, AgentState, AgentStatus, AskDelivery, BudgetPark,
    BudgetScope, BudgetWindow, COMPACTING_WINDOW_SECS, ContextSeverity, DelegatedWait,
    DelegatedWaitStart, IdleStop, KeptVerdict, OpenAsk, PendingIdleStop, PendingWait,
    PendingWaitClass, PendingWaitTarget, PendingWaitTrigger, QueuedAsk, TurnCompletion,
    is_turn_dead, settled_outcome, single_line_description,
};
pub use support_levels::{
    AdapterSupport, AreaProgress, MissingElement, MissingOutcome, ProgressByArea, SupportLevel,
    support_levels,
};
use tools::ToolErr;
pub(crate) use tools::keeps_model;
pub(crate) use tools::{
    RimzClaim, ToolNotice, canonical_tool_name, find_definition_model, native_claim, native_tool,
    render_launch_tool_args, split_variant, strip_variants, system_prompt_appends, tools_required,
    tools_ride_prompt,
};
pub use tools::{
    ToolSet, applied_tools, definition_model_kind, runs_other_providers_models,
    skills_lack_skill_tool,
};
use transcript::{TranscriptMessage, TranscriptPage, TranscriptPosition, TranscriptRole};
use transcript_fs::read_transcript_lines;
use transcript_fs::{
    read_transcript_tail, read_transcript_tail_with_budget, read_transcript_tail_with_status,
};

pub mod plugins;
pub mod skills;

/// Routine `rimz` command prefixes auto-approved for agents in RimZ-driven flows.
///
/// Changing this list moves three pins with it: the list in `docs/reference/agent-support.md`,
/// Claude's settings test, and Codex's rules golden. Before adding a command group rather than one
/// verb, read its clap enum including hidden verbs and flags (`docs/contributing/agent-adapters.md`
/// § Launch surface and routine verbs).
const ROUTINE_RIMZ_PREFIXES: &[&str] = &[
    "rimz message",
    "rimz agents",
    "rimz subagents",
    "rimz teams",
    "rimz asks",
    "rimz answer",
    "rimz submit",
    "rimz shell",
    "rimz watch",
    "rimz pane list",
    "rimz pane capture",
    "rimz loop show",
    "rimz loop logs",
    "rimz workflow run",
    "rimz workflow list",
    "rimz workflow catalog",
    "rimz workflow show",
    "rimz workflow wait",
    "rimz workflow cancel",
    "rimz workflow resume",
    "rimz workflow validate",
    "rimz workflow types",
    "rimz workflow try",
    "rimz packs list",
    "rimz packs show",
    "rimz packs diff",
    "rimz lsp def",
    "rimz lsp refs",
    "rimz lsp hover",
    "rimz lsp impl",
    "rimz lsp callers",
    "rimz lsp callees",
    "rimz lsp symbols",
    "rimz lsp find",
    "rimz lsp show",
    "rimz lsp check",
    "rimz lsp list",
    "rimz lsp status",
    "rimz notes add",
    "rimz notes list",
];

#[cfg(test)]
pub(crate) fn routine_rimz_prefixes() -> &'static [&'static str] {
    ROUTINE_RIMZ_PREFIXES
}

#[derive(Debug, thiserror::Error)]
pub enum AgentErr {
    #[error("unknown agent integration `{0}`")]
    Unknown(String),
    #[error("install failed for {agent}: {reason}")]
    Install { agent: &'static str, reason: String },
    #[error("io error installing {agent} hooks at {path}: {source}")]
    InstallIo {
        agent: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("serializing {agent} hook config: {source}")]
    InstallSerialize {
        agent: &'static str,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("parsing existing {agent} hook config at {path}: {source}")]
    InstallParse {
        agent: &'static str,
        path: PathBuf,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("writing hook config: {0}")]
    WriteHookConfig(#[from] crate::disk::atomic::AtomicErr),
}

pub type Result<T> = std::result::Result<T, AgentErr>;

/// Simulate Codex's Trust all for fixtures, excluding any named catalog events.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub fn trust_hook_config_for_test(path: &Path, excluded_events: &[&str]) -> Result<()> {
    adapters::codex::trust_hook_config_for_test(path, excluded_events)
}

/// Machine policy for provider-managed hook installation.
#[derive(Clone, Copy, Debug)]
pub struct HookInstallOptions {
    pub allow_routine_rimz: bool,
}

impl Default for HookInstallOptions {
    fn default() -> Self {
        Self {
            allow_routine_rimz: true,
        }
    }
}

/// A provider setting that prevents an explicitly requested capability.
#[derive(Clone, Debug)]
pub struct SettingsConflict {
    pub path: PathBuf,
    pub key: &'static str,
    pub value: Value,
    pub fix: String,
}

impl std::fmt::Display for SettingsConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}: {}: {}; {}",
            self.path.display(),
            self.key,
            self.value,
            self.fix
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchPreset {
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Native auto-compaction window as a canonical decimal token count.
    pub auto_compact: Option<String>,
    /// Absolute path to a file whose contents replace the agent's base system
    /// prompt. Resolved and existence-checked by the launcher before render.
    pub system_prompt_file: Option<PathBuf>,
    /// Absolute paths composed in order into the replacement system prompt.
    /// A non-empty launch override replaces the profile's complete list.
    pub append_system_prompt_files: Vec<PathBuf>,
    /// Provider fast mode: `Some(true)` renders the adapter's fast switch and
    /// `Some(false)` its off switch, each replacing a rendered one; `None`
    /// leaves argv as it is.
    pub fast: Option<bool>,
}

impl LaunchPreset {
    pub(crate) fn is_empty(&self) -> bool {
        self.model.as_deref().is_none_or(str::is_empty)
            && self.effort.as_deref().is_none_or(str::is_empty)
            && self.auto_compact.as_deref().is_none_or(str::is_empty)
            && self.system_prompt_file.is_none()
            && self.append_system_prompt_files.is_empty()
            && self.fast.is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetField {
    Model,
    Effort,
    AutoCompact,
    SystemPromptFile,
}

impl PresetField {
    pub(crate) const fn flag_name(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Effort => "effort",
            Self::AutoCompact => "auto-compact",
            Self::SystemPromptFile => "system-prompt-file",
        }
    }

    pub(crate) fn launch_preset(self, value: String) -> LaunchPreset {
        let mut preset = LaunchPreset::default();
        match self {
            Self::Model => preset.model = Some(value),
            Self::Effort => preset.effort = Some(value),
            Self::AutoCompact => preset.auto_compact = Some(value),
            Self::SystemPromptFile => preset.system_prompt_file = Some(value.into()),
        }
        preset
    }
}

/// How a launch-preset field reaches the agent's arguments or environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PresetArgMatcher {
    /// A single-use named flag: `--model VALUE` or `--model=VALUE`.
    Flag(Vec<String>),
    /// A single-use named flag whose value is prompt text rather than a path.
    TextFlag(Vec<String>),
    /// An environment variable whose value is a replacement file path.
    EnvPathVar(String),
    /// A config member carried in an environment variable, edited by the launch-env hook.
    EnvConfigMember { var: String, member: String },
    /// A repeatable config override carrying the field as `<flag> <key>=VALUE`.
    ConfigKey { flags: Vec<String>, key: String },
    /// A provider-owned agent file that carries the prompt, selected by name
    /// through this flag: `--agent NAME`. No room artifact, argv value, or env
    /// carries the text itself.
    AgentFile(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PresetArgOccurrence {
    pub(crate) argv_range: std::ops::Range<usize>,
    pub(crate) value: String,
}

impl PresetArgOccurrence {
    /// This occurrence as `argv`, the args it was found in, spells it: the flag
    /// that matched, of the several a matcher may accept, and a `--flag=VALUE`
    /// kept as one word.
    pub(crate) fn written(&self, argv: &[String]) -> String {
        argv[self.argv_range.clone()].join(" ")
    }
}

impl PresetArgMatcher {
    /// Remove every occurrence of this typed setting from provider argv.
    ///
    /// Environment-only settings leave argv unchanged.
    pub(crate) fn remove_occurrences(&self, argv: &mut Vec<String>) {
        for occurrence in self.occurrences(argv).iter().rev() {
            argv.drain(occurrence.argv_range.clone());
        }
    }

    pub(crate) fn occurrences(&self, argv: &[String]) -> Vec<PresetArgOccurrence> {
        let mut occurrences = Vec::new();
        let mut index = 0;
        while index < argv.len() {
            let occurrence = match self {
                Self::Flag(flags) | Self::TextFlag(flags) => flag_occurrence(flags, argv, index),
                Self::AgentFile(flag) => flag_occurrence(std::slice::from_ref(flag), argv, index),
                Self::ConfigKey { flags, key } => flags.iter().find_map(|flag| {
                    let prefix = format!("{key}=");
                    if argv[index] == *flag {
                        argv.get(index + 1)
                            .and_then(|value| value.strip_prefix(&prefix))
                            .map(|value| PresetArgOccurrence {
                                argv_range: index..index + 2,
                                value: value.to_owned(),
                            })
                    } else {
                        argv[index]
                            .strip_prefix(flag)
                            .and_then(|suffix| suffix.strip_prefix('='))
                            .and_then(|value| value.strip_prefix(&prefix))
                            .map(|value| PresetArgOccurrence {
                                argv_range: index..index + 1,
                                value: value.to_owned(),
                            })
                    }
                }),
                Self::EnvPathVar(_) | Self::EnvConfigMember { .. } => None,
            };
            if let Some(occurrence) = occurrence {
                index = occurrence.argv_range.end;
                occurrences.push(occurrence);
            } else {
                index += 1;
            }
        }
        occurrences
    }
}

/// A named flag at `index`: `--flag VALUE` or `--flag=VALUE`.
fn flag_occurrence(flags: &[String], argv: &[String], index: usize) -> Option<PresetArgOccurrence> {
    flags.iter().find_map(|flag| {
        if argv[index] == *flag {
            argv.get(index + 1).map(|value| PresetArgOccurrence {
                argv_range: index..index + 2,
                value: value.clone(),
            })
        } else {
            argv[index]
                .strip_prefix(flag)
                .and_then(|suffix| suffix.strip_prefix('='))
                .map(|value| PresetArgOccurrence {
                    argv_range: index..index + 1,
                    value: value.to_owned(),
                })
        }
    })
}

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum PresetErr {
    #[error(
        "agent `{agent}` does not support profile {field} value `{value}`; use one of {} or remove it",
        .values.join(", ")
    )]
    UnsupportedValue {
        agent: &'static str,
        field: &'static str,
        value: String,
        values: &'static [&'static str],
    },
    #[error("{}", format_unsupported_field(agent, field, *reason))]
    UnsupportedField {
        agent: &'static str,
        field: &'static str,
        reason: Option<&'static str>,
    },
    #[error("agent `{agent}` has no fast-mode launch switch; {fix}")]
    UnsupportedFast {
        agent: &'static str,
        fix: &'static str,
    },
}

fn format_unsupported_field(agent: &str, field: &str, reason: Option<&str>) -> String {
    match reason {
        Some(reason) => {
            format!("agent `{agent}` does not support profile field `{field}`; {reason}; remove it")
        }
        None => format!(
            "agent `{agent}` does not support profile field `{field}`; remove it or pass provider-specific flags after `--`"
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentHookClass {
    /// Non-blocking event that may carry a status/mode/task transition for
    /// the agent rollup (`SessionStart`, `UserPromptSubmit`, `Stop`, …). Per
    /// `docs/internals/agents/model.md`, lifecycle is the durable state channel.
    /// Whether a lifecycle event records anything is decided by
    /// [`HookOutput::lifecycle`] carrying an observation.
    Lifecycle,
    AwaitingUser,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassifiedHook {
    pub class: AgentHookClass,
    pub ask_kind: Option<AskKind>,
    pub event_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookIngressIgnoreReason {
    ClaudeRemoteControl,
    CodexInternalAppServer,
    DroidStockTui,
    MuseChildThread,
}

impl HookIngressIgnoreReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeRemoteControl => "claude_remote_control",
            Self::CodexInternalAppServer => "codex_internal_app_server",
            Self::DroidStockTui => "droid_stock_tui",
            Self::MuseChildThread => "muse_child_thread",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HookIngressOwner {
    pub pid: Option<u32>,
    pub kind: RuntimeOwnerKind,
}

impl HookIngressOwner {
    pub const fn agent(pid: Option<u32>) -> Self {
        Self {
            pid,
            kind: RuntimeOwnerKind::Agent,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookIngressAcceptance {
    pub owner: HookIngressOwner,
}

impl HookIngressAcceptance {
    pub fn agent(pid: Option<u32>) -> Self {
        Self {
            owner: HookIngressOwner::agent(pid),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookIngressDecision {
    Ignore(HookIngressIgnoreReason),
    Accept(HookIngressAcceptance),
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub struct ClassificationSample {
    pub event_name: &'static str,
    pub payload: Value,
    pub expected: ClassifiedHook,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub struct SpendFixture {
    pub session_id: &'static str,
    pub file_name: &'static str,
    pub body: SpendFixtureBody,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub struct ContextCostFixture {
    pub payload: Value,
}

/// One producer of an agent's model fields and effort, driven by the check that the effort
/// stays out of the model id and display name.
#[cfg(test)]
#[derive(Clone, Debug)]
pub struct ContextModelFixture {
    /// The effort the producer reports, lowercase.
    pub effort: &'static str,
    pub producer: ContextModelProducer,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub enum ContextModelProducer {
    /// A payload `observe_context` reads.
    Push {
        source: &'static str,
        payload: Value,
    },
    /// Provider files `local_context_refresh` reads, written under a temporary root. The
    /// first file is the transcript the refresh is handed, and each `home_env` key names
    /// the root.
    Local {
        agent_id: &'static str,
        files: Vec<(&'static str, &'static str)>,
        home_env: &'static [&'static str],
    },
    /// A hook payload whose observation carries the launch model and effort.
    Hook {
        event_name: &'static str,
        payload: Value,
    },
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub struct DerivedAskFixture {
    pub event_name: &'static str,
    pub payload: Value,
    pub transcript_file_name: &'static str,
    pub transcript_body: &'static str,
    pub expected_kind: AskKind,
}

#[cfg(test)]
#[derive(Clone, Debug)]
pub enum SpendFixtureBody {
    Jsonl(&'static str),
    OpencodeSqlite { data: &'static str },
}

/// One adapter-owned fixture set for registry-wide conformance checks.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub struct AdapterConformance {
    pub classification: Vec<ClassificationSample>,
    pub spend: Option<SpendFixture>,
    pub context_cost: Option<ContextCostFixture>,
    pub context_model: Vec<ContextModelFixture>,
    pub derived_ask: Option<DerivedAskFixture>,
    pub local_session: Option<LocalSessionObservation>,
}

#[cfg(test)]
impl AdapterConformance {
    /// Deduplicated native event surface represented by the full corpus.
    pub(crate) fn native_event_names(&self) -> Vec<&'static str> {
        let mut events = Vec::new();
        for sample in &self.classification {
            if !events.contains(&sample.event_name) {
                events.push(sample.event_name);
            }
        }
        events
    }
}

#[cfg(test)]
impl ClassificationSample {
    pub(crate) fn new(
        event_name: &'static str,
        payload: Value,
        class: AgentHookClass,
        ask_kind: Option<AskKind>,
    ) -> Self {
        Self {
            event_name,
            payload,
            expected: ClassifiedHook {
                class,
                ask_kind,
                event_name: event_name.to_owned(),
            },
        }
    }
}

/// Result of installing hooks. The CLI uses these fields to render the
/// per-agent event count and every config file touched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookInstallReport {
    pub agent: &'static str,
    /// Config files the installer wrote.
    pub files: Vec<HookInstallFileReport>,
    /// Event names installed (e.g. `SessionStart`, `PermissionRequest`).
    pub installed_events: Vec<String>,
    /// The RimZ mod folder the install wrote, as in
    /// [`HookInstallPreview::plugin_dir`], so the receipt names its files as the
    /// consent did. `None` for agents RimZ ships no mod for.
    pub plugin_dir: Option<PathBuf>,
}

/// One config file written by a completed hook install or uninstall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookInstallFileReport {
    pub path: PathBuf,
    /// True when the file existed before the operation.
    pub existed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookInstallPreview {
    pub agent: &'static str,
    pub files: Vec<HookInstallFilePreview>,
    pub planned_events: Vec<String>,
    /// How the install changes the agent's statusline, for the one-line consent
    /// summary that keeps the wrap a visible security surface. The full change
    /// is also in the matching file artifact's diff. `None` for agents that manage no
    /// statusline (Codex).
    pub status_line_change: Option<StatusLineChange>,
    /// The RimZ mod folder the install lists in the provider's plugin-folder
    /// setting (Claude's `env.CLAUDE_CODE_PLUGIN_DIRS`), named in the consent
    /// summary because the provider loads its code into every session of the
    /// account, or the policy that keeps the install from listing it. `None`
    /// for agents RimZ ships no mod for.
    pub plugin_dir: Option<ModPlan>,
}

/// What a hook install does with the RimZ mod.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModPlan {
    /// Writes the folder and lists it in the provider's plugin-folder setting.
    Listed(PathBuf),
    /// Writes no folder and removes RimZ's own entry from the setting.
    Skipped(ModBlocker),
}

/// A provider's managed policy that keeps RimZ's mod from loading: the key and
/// the managed settings file that sets it. The room runs as if the mod were
/// absent, so this warns and never refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModBlocker {
    pub agent: &'static str,
    pub key: &'static str,
    pub file: PathBuf,
    /// The key also turns off the provider's settings hooks, RimZ's included.
    pub disables_hooks: bool,
}

impl std::fmt::Display for ModBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            agent, key, file, ..
        } = self;
        write!(
            f,
            "{agent}'s managed setting `{key}` in {} keeps the RimZ mod from loading",
            file.display()
        )?;
        if self.disables_hooks {
            write!(
                f,
                " and turns off RimZ's settings hooks, so {agent} sessions send RimZ no hook \
                 events; once an administrator removes the key, `rimz hooks install {agent}` \
                 restores both"
            )
        } else {
            write!(
                f,
                "; RimZ reads {agent} sessions from its hooks and transcripts instead, and \
                 `rimz hooks install {agent}` restores the mod once an administrator removes \
                 the key"
            )
        }
    }
}

/// One exact config-file change in a hook-install preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookInstallFilePreview {
    pub path: PathBuf,
    pub original: Option<String>,
    pub candidate: String,
    pub existed: bool,
}

/// What `rimz hooks install` does to the agent's statusline command, surfaced
/// in the consent gate alongside the hook diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusLineChange {
    /// No prior statusline; install adds RimZ's reader.
    Added,
    /// Wraps the user's existing statusline command, restored on uninstall.
    /// `original` is the user's command, shown verbatim in the summary.
    Wrapping { original: String },
    /// Re-install over an identical RimZ wrap — no change.
    Unchanged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookUninstallReport {
    pub agent: &'static str,
    pub files: Vec<HookInstallFileReport>,
    pub removed_events: Vec<String>,
}

/// Trigger path for adapter-owned enrichment refreshes.
#[derive(Clone, Copy, Debug)]
pub enum RefreshTrigger<'a> {
    /// Native event name on the hook path.
    Hook(&'a str),
    /// Local transcript refresh on a producer pass, or an explicit card refresh.
    Tick,
    /// Filesystem watcher response to transcript growth.
    Watch,
}

/// Context for `ContextCapability::context_refresh_spawn`: the session and
/// workspace to refresh, plus the model hint its latest observation resolved.
/// On [`RefreshTrigger::Tick`] and [`RefreshTrigger::Watch`], callers pass
/// `server_url: None`.
pub struct LifecycleRefreshCtx<'a> {
    pub agent_id: &'a str,
    pub workspace_id: &'a crate::ids::WorkspaceId,
    pub model_hint: Option<&'a str>,
    pub server_url: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleRefreshRequest {
    pub kind: crate::ids::AgentKind,
    pub session_id: String,
    pub workspace_id: crate::ids::WorkspaceId,
    pub model: Option<String>,
    pub server_url: Option<String>,
}

/// The detached `rimz agents refresh-context` helper request: the one command
/// that runs `ContextCapability::refresh_session_context` for any provider.
fn refresh_context_argv(kind: &str, ctx: &LifecycleRefreshCtx<'_>) -> Vec<String> {
    crate::child_process::agent_helper_argv(
        "refresh-context",
        &LifecycleRefreshRequest {
            kind: crate::ids::AgentKind::new_unchecked(kind),
            session_id: ctx.agent_id.to_owned(),
            workspace_id: ctx.workspace_id.clone(),
            model: ctx.model_hint.map(str::to_owned),
            server_url: ctx.server_url.map(str::to_owned),
        },
    )
}

/// Stat gate for a bounded transcript, rollout, or telemetry tail read. Producers persist it
/// beside the sidecar so a high-frequency hook can stat-gate local enrichment
/// before reading the tail again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptStat {
    pub mtime_secs: i64,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub mtime_nanos: u32,
    pub len: u64,
    /// Provider-owned companion files whose bytes participate in the same local
    /// context reading. Droid pairs its conversation JSONL with the sibling
    /// settings snapshot so either an AskUser record or fresh token telemetry
    /// invalidates one stat gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion: Option<TranscriptCompanionStat>,
}

/// Resumable per-request spend and raw token-split fold over a session's local transcript.
///
/// Antigravity and Codex publish `total_usd` as the card's cost, which enters live budgets;
/// Claude's refresh reads only the token counters.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalSpendFold {
    pub cursor: spending::SpendCursor,
    pub total_usd: f64,
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub cache_read: u64,
    /// Last absorbed response group, retained across suffix parses so
    /// contiguous duplicate rows are skipped or replace their earlier forms.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    last_requests: Vec<FoldedRequest>,
    #[serde(default, skip_serializing_if = "is_false")]
    dedup_window_ready: bool,
    /// True while the fold contains at least one row whose named model was missing from the
    /// price book that folded it.
    #[serde(default, skip_serializing_if = "is_false")]
    unpriced: bool,
    /// Build fingerprint of the price book that last folded an unpriced row; `None` stands for
    /// the embedded-snapshot fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    book_fingerprint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct FoldedRequest {
    key: Option<(String, Option<String>)>,
    group: Option<FoldedRequestGroup>,
    cost_usd: f64,
    input: u64,
    output: u64,
    cache_write: u64,
    cache_read: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    has_speed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum FoldedRequestGroup {
    Request(String),
    Message(String),
}

impl LocalSpendFold {
    /// Resume a persisted fold when its cursor and duplicate window are valid.
    /// Folds written before the window existed replay once from byte zero.
    fn resume(prior: Option<&Self>, file_len: u64) -> Self {
        let fold = prior.cloned().unwrap_or_default();
        if fold.cursor.offset > file_len || fold.needs_dedup_replay() {
            return Self::default();
        }
        fold
    }

    fn absorb(&mut self, entries: &[spending::CachedEntry]) {
        self.dedup_window_ready = true;
        for entry in entries {
            let request = FoldedRequest::from(entry);
            let Some(group) = request.group.as_ref() else {
                self.last_requests.clear();
                self.add(&request);
                continue;
            };
            if self
                .last_requests
                .first()
                .and_then(|previous| previous.group.as_ref())
                != Some(group)
            {
                self.last_requests.clear();
            }
            if let Some(index) = self
                .last_requests
                .iter()
                .position(|previous| previous.key == request.key)
            {
                let previous = &self.last_requests[index];
                if spending::should_replace_usage_duplicate(
                    request.token_total(),
                    request.has_speed,
                    previous.token_total(),
                    previous.has_speed,
                ) {
                    let previous = previous.clone();
                    self.subtract(&previous);
                    self.add(&request);
                    self.last_requests[index] = request;
                }
                continue;
            }
            self.add(&request);
            self.last_requests.push(request);
        }
    }

    fn needs_dedup_replay(&self) -> bool {
        self.cursor.offset > 0 && !self.dedup_window_ready
    }

    /// Whether this fold holds at least one row priced at $0 because its named model was
    /// missing from the price book.
    fn has_unpriced(&self) -> bool {
        self.unpriced
    }

    /// Whether this fold must replay from byte zero because it holds unpriced rows and the
    /// active price book fingerprint changed (`None` is the embedded-snapshot fallback).
    fn needs_reprice(&self, book_fingerprint: Option<&str>) -> bool {
        self.unpriced && self.book_fingerprint.as_deref() != book_fingerprint
    }

    /// Record whether the latest parse left any named model unpriced under `book_fingerprint`.
    /// Resumed folds stay marked until a full replay prices every row.
    fn record_pricing(&mut self, has_unknown_models: bool, book_fingerprint: Option<&str>) {
        if has_unknown_models {
            self.unpriced = true;
            self.book_fingerprint = book_fingerprint.map(str::to_owned);
        }
    }

    fn add(&mut self, request: &FoldedRequest) {
        self.total_usd += request.cost_usd;
        self.input = self.input.saturating_add(request.input);
        self.output = self.output.saturating_add(request.output);
        self.cache_write = self.cache_write.saturating_add(request.cache_write);
        self.cache_read = self.cache_read.saturating_add(request.cache_read);
    }

    fn subtract(&mut self, request: &FoldedRequest) {
        self.total_usd -= request.cost_usd;
        self.input = self.input.saturating_sub(request.input);
        self.output = self.output.saturating_sub(request.output);
        self.cache_write = self.cache_write.saturating_sub(request.cache_write);
        self.cache_read = self.cache_read.saturating_sub(request.cache_read);
    }

    fn session_usage(&self) -> Option<AgentSessionUsage> {
        (self.input > 0 || self.output > 0 || self.cache_write > 0 || self.cache_read > 0)
            .then_some(AgentSessionUsage {
                input_tokens: Some(self.input),
                output_tokens: Some(self.output),
                cache_creation_input_tokens: Some(self.cache_write),
                cache_read_input_tokens: Some(self.cache_read),
                thinking_tokens: None,
            })
    }
}

impl From<&spending::CachedEntry> for FoldedRequest {
    fn from(entry: &spending::CachedEntry) -> Self {
        Self {
            key: entry.message_id.clone().map(|message_id| {
                (
                    message_id.into_string(),
                    entry.request_id.clone().map(String::from),
                )
            }),
            group: entry.message_id.as_deref().map(|message_id| {
                entry.request_id.clone().map(String::from).map_or_else(
                    || {
                        FoldedRequestGroup::Message(
                            advisor_parent_message_id(message_id).to_owned(),
                        )
                    },
                    FoldedRequestGroup::Request,
                )
            }),
            cost_usd: entry.cost_usd,
            input: entry.input,
            output: entry.output,
            cache_write: entry.cache_write,
            cache_read: entry.cache_read,
            has_speed: entry.has_speed,
        }
    }
}

fn advisor_parent_message_id(message_id: &str) -> &str {
    message_id
        .rsplit_once(":advisor:")
        .filter(|(_, index)| index.parse::<usize>().is_ok())
        .map_or(message_id, |(parent, _)| parent)
}

impl FoldedRequest {
    fn token_total(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_write)
            .saturating_add(self.cache_read)
    }
}

impl TranscriptStat {
    /// Read the stat gate of a transcript-like file.
    pub fn from_path(path: &Path) -> Option<Self> {
        let metadata = std::fs::metadata(path).ok()?;
        let modified = metadata.modified().ok()?;
        let since_epoch = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(Self {
            mtime_secs: i64::try_from(since_epoch.as_secs()).unwrap_or(i64::MAX),
            mtime_nanos: since_epoch.subsec_nanos(),
            len: metadata.len(),
            companion: None,
        })
    }

    /// Newest usable whole-second modification time across every file in this
    /// logical source. Spending age checks operate in Unix seconds, so times
    /// before the epoch retain the existing best-effort zero fallback.
    fn newest_mtime_secs(&self) -> u64 {
        let newest = self.companion.map_or(self.mtime_secs, |companion| {
            self.mtime_secs.max(companion.mtime_secs)
        });
        u64::try_from(newest).unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptCompanionStat {
    pub mtime_secs: i64,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub mtime_nanos: u32,
    pub len: u64,
}

impl From<TranscriptStat> for TranscriptCompanionStat {
    fn from(stat: TranscriptStat) -> Self {
        Self {
            mtime_secs: stat.mtime_secs,
            mtime_nanos: stat.mtime_nanos,
            len: stat.len,
        }
    }
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Context for `ContextCapability::local_context_refresh`: the session to refresh,
/// its current model hint, and the local-source gate state from the latest
/// sidecar.
pub struct LocalContextRefreshCtx<'a> {
    /// The env the provider home resolves from; the ambient env for the default account.
    pub login_env: &'a BTreeMap<String, String>,
    pub agent_id: &'a str,
    pub model_hint: Option<&'a str>,
    /// Stored name used to suppress unchanged local title writes.
    pub prior_session_name: Option<&'a str>,
    /// Stored provider-reported display name from a prior rich-context push.
    pub prior_model_display_name: Option<&'a str>,
    /// Transcript path carried by the current hook payload, if any.
    pub current_transcript_path: Option<&'a str>,
    pub prior_transcript_path: Option<&'a str>,
    pub prior_transcript_stat: Option<&'a TranscriptStat>,
    /// Catalog/config inputs already reflected in the sidecar's model limits.
    pub prior_model_context_limits_key: Option<&'a context::record::ModelContextLimitsKey>,
    pub prior_spend_fold: Option<&'a LocalSpendFold>,
    /// Arrival of the row's settleable permission ask
    /// (`AgentState::settleable_permission_since`), when the caller knows the row.
    pub open_permission_since: Option<Timestamp>,
    pub prior_permission_settle: Option<context::PermissionSettle>,
    /// Persistent shared `pricing.v1.sqlite`, for adapters that price token
    /// counts into card dollars. The spending producer owns writes.
    pub shared_pricing_cache_path: &'a Path,
}

impl LocalContextRefreshCtx<'_> {
    fn changed_transcript(&self, stat: TranscriptStat) -> Option<TranscriptStat> {
        (self.prior_transcript_stat != Some(&stat)).then_some(stat)
    }
}

/// Display-only context derived from a local transcript, rollout, or telemetry read. The
/// adapter owns the provider mapping; the CLI owns merging and writing the
/// sidecar.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocalContextRefresh {
    /// Explicit field and token merge policy owned by the adapter.
    pub context: LocalContextPatch,
    /// Latest local source. `None` means the prior source disappeared.
    pub transcript_path: Option<String>,
    pub transcript_stat: Option<TranscriptStat>,
    /// Latest model-limits inputs; every local refresh replaces this gate.
    pub model_context_limits_key: Option<context::record::ModelContextLimitsKey>,
    /// Resumable pricing state is sparse: an absent new fold preserves the old one.
    pub spend_fold: FieldPatch<LocalSpendFold>,
}

/// Lifecycle fields projected by a provider-owned local session store.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalSessionState {
    pub status: AgentStatus,
    pub phase: TurnPhase,
    pub latest_prompt: Option<String>,
    pub native_prompt_detail: Option<String>,
    pub waiting_since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AgentUsageSummary>,
}

/// The lifecycle authority carried by a local session observation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LocalSessionProjection {
    /// The provider store proves identity and activity bounds only. Snapshot
    /// merge preserves exact durable lifecycle truth and synthesizes idle only
    /// when no durable session state exists.
    IdentityOnly,
    /// The provider store validates and folds lifecycle truth itself.
    Lifecycle(Box<LocalSessionState>),
}

/// Provider-owned local session binding evidence normalized for transient
/// sidebar projection. Adapters validate native paths and payloads before
/// constructing this shape; snapshot code never sees provider wire records.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalSessionObservation {
    pub kind: crate::ids::AgentKind,
    pub session_id: crate::ids::AgentSessionId,
    pub workspace: PathBuf,
    pub transcript_path: PathBuf,
    pub created_at: Timestamp,
    /// Adapter-authorized evidence for fresh same-cwd binding. This is
    /// independent of transcript activity: a provider may establish a safe
    /// session identity before its first lifecycle record exists.
    pub fresh_binding_at: Option<Timestamp>,
    /// Timestamp of the first real transcript or lifecycle record.
    pub first_event_at: Option<Timestamp>,
    pub last_activity: Timestamp,
    pub projection: LocalSessionProjection,
    /// The account whose home the session was discovered in; `None` is the
    /// provider's own `default` home, as on [`AgentState::login`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<crate::ids::LoginName>,
}

/// A detached `rimz` helper an adapter requests after a lifecycle event lands
/// — just the argv. `hook_drain::spawn_refresh_detached`
/// owns the spawn discipline (fresh, fully-nulled stdio; fire-and-forget), so
/// adapters stay pure mappers.
pub struct RefreshSpawn {
    /// Arguments to the `rimz` binary itself.
    pub args: Vec<String>,
}

/// Dynamic remote-control state read from the agent's own machine-local
/// settings and the already-published account cache. Static capability still
/// lives in [`AgentSpec`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoteControlStatus {
    /// Existing pane sessions auto-enable their own remote-control surface.
    pub pane_auto: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnLifecycleNeed {
    None,
    Required,
}

#[derive(Debug, thiserror::Error)]
pub enum HookPreflightErr {
    #[error("turn lifecycle unsupported: {reason}")]
    TurnLifecycleUnsupported { reason: String },
    #[error("hooks missing")]
    HooksMissing,
    #[error("hooks untrusted: {hooks}")]
    HooksUntrusted { hooks: String, fix: String },
    #[error("hooks disabled: {reason}")]
    HooksDisabled { reason: String, fix: String },
}

/// Why RimZ can read nothing from a recognized, sessionless agent pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotTrackedReason {
    HooksMissing,
    HooksBlocked,
    ModeNotFollowed,
}

/// A known reporting gap and the full action to show after `tip: `.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotTracked {
    pub reason: NotTrackedReason,
    pub fix: String,
}

pub(crate) fn not_tracked_hooks(
    adapter: &AgentDefinition,
    login_env: &BTreeMap<String, String>,
) -> Option<NotTracked> {
    let spec = adapter.spec();
    if !spec.has_wired_hook_install()
        || spec.capabilities.local_session_discovery != LocalSessionDiscovery::Unsupported
    {
        return None;
    }
    let (reason, fix) = match preflight_hooks(adapter, login_env, TurnLifecycleNeed::None) {
        Err(HookPreflightErr::HooksMissing) => (
            NotTrackedReason::HooksMissing,
            login::home_fix(
                &crate::ids::AgentKind::new_unchecked(spec.kind),
                &crate::ids::LoginName::default(),
            ),
        ),
        Err(
            HookPreflightErr::HooksUntrusted { fix, .. }
            | HookPreflightErr::HooksDisabled { fix, .. },
        ) => (NotTrackedReason::HooksBlocked, fix),
        Ok(()) | Err(HookPreflightErr::TurnLifecycleUnsupported { .. }) => return None,
    };
    Some(NotTracked {
        reason,
        fix: format!("{fix}, then restart"),
    })
}

/// Check turn-lifecycle readiness and, for a kind with a wired hook install
/// ([`AgentSpec::has_wired_hook_install`]), its managed hook disablement,
/// installation, and trust before a hook-driven operation starts.
///
/// Kinds without a wired hook install wire hooks outside RimZ, so their
/// declared turn-lifecycle readiness is the contract and managed-install
/// checks are skipped.
pub fn preflight_hooks(
    adapter: &AgentDefinition,
    login_env: &BTreeMap<String, String>,
    lifecycle: TurnLifecycleNeed,
) -> std::result::Result<(), HookPreflightErr> {
    if let Some(reason) = turn_lifecycle_gap(adapter.spec().capabilities.turn_lifecycle, lifecycle)
    {
        return Err(HookPreflightErr::TurnLifecycleUnsupported {
            reason: reason.to_owned(),
        });
    }
    if !adapter.spec().has_wired_hook_install() {
        return Ok(());
    }
    let integration = adapter.managed_integration();
    if let Some(disabled) =
        integration.and_then(|integration| integration.hooks_disabled(login_env))
    {
        return Err(disabled);
    }
    if !adapter.hooks_installed(login_env) {
        return Err(HookPreflightErr::HooksMissing);
    }
    let untrusted = integration.map_or_else(Vec::new, |integration| {
        integration.untrusted_preflight_hooks(login_env)
    });
    if !untrusted.is_empty() {
        return Err(HookPreflightErr::HooksUntrusted {
            hooks: untrusted.join(", "),
            fix: hook_trust_fix(adapter.spec().kind),
        });
    }
    Ok(())
}

/// Why an unattended run may not start in its working directory. The home
/// case carries no fix: only the entry knows how its user moves the run.
#[derive(Debug, thiserror::Error)]
pub enum LaunchDirRefusal {
    #[error("`{}` is the home directory, where an unattended agent cannot be started", dir.display())]
    Home { dir: PathBuf },
    #[error(
        "{kind}{} has no trust decision and would stop at its trust prompt for `{}`{}: {fix}",
        account.as_ref().map_or_else(String::new, |name| format!(" account `{name}`")),
        dir.display(),
        trust_key_note(kind, key.as_deref())
    )]
    Undecided {
        kind: &'static str,
        /// The named account whose decision is missing; `None` for the default account.
        account: Option<crate::ids::LoginName>,
        dir: PathBuf,
        /// The directory the provider keys its trust on, when it is not `dir`: the fix names it.
        key: Option<PathBuf>,
        fix: String,
    },
    #[error(
        "{kind} is saved untrusted and will stop at its Folder access prompt on every launch \
         for `{}`: {fix}",
        dir.display()
    )]
    Restricted {
        kind: &'static str,
        dir: PathBuf,
        fix: String,
    },
}

fn trust_key_note(kind: &str, key: Option<&Path>) -> String {
    key.map_or_else(String::new, |key| {
        format!(
            " ({kind} keys its trust for that directory on `{}`)",
            key.display()
        )
    })
}

/// Check the working directory for supervised panes.
/// The login's `$HOME` is refused for every kind, ahead of folder trust: no
/// one answers an unattended run's trust prompt, and Claude never saves trust
/// there. Added directories may name `$HOME` because the agent does not start there.
pub fn preflight_launch_dir(
    adapter: &AgentDefinition,
    cwd: &Path,
    repo_root: Option<&Path>,
    login_env: &BTreeMap<String, String>,
    mode: LaunchDirMode,
) -> std::result::Result<(), LaunchDirRefusal> {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.into());
    let home = login_env.get("HOME").filter(|home| !home.is_empty());
    if mode != LaunchDirMode::Added
        && home.is_some_and(|home| canonical(Path::new(home)) == canonical(cwd))
    {
        return Err(LaunchDirRefusal::Home {
            dir: cwd.to_path_buf(),
        });
    }
    match adapter.folder_trust(cwd, repo_root, login_env) {
        Some(FolderTrust::Undecided(gap)) if mode == LaunchDirMode::Supervised => {
            Err(LaunchDirRefusal::Undecided {
                kind: adapter.spec().kind,
                account: None,
                dir: cwd.to_path_buf(),
                key: (canonical(&gap.key) != canonical(cwd)).then(|| gap.key.clone()),
                fix: gap.launch_fix(
                    adapter.spec().kind,
                    cwd,
                    adapter.folder_trust_covers_children(),
                ),
            })
        }
        Some(FolderTrust::Restricted { key }) => Err(LaunchDirRefusal::Restricted {
            kind: adapter.spec().kind,
            dir: key,
            fix: format!(
                "{}; RimZ leaves the saved decision alone",
                FolderTrust::RESTRICTED_FIX
            ),
        }),
        _ => Ok(()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchDirMode {
    Supervised,
    /// File access only: allow home and undecided trust, but refuse saved-untrusted decisions.
    Added,
    /// A checkout displaced by empty-dir placement: allow undecided trust, but refuse home
    /// and saved-untrusted decisions.
    Displaced,
}

/// Keep an unbound, untracked frontend as a process rather than an idle agent.
pub(crate) fn is_untracked_frontend(kind: &str, cmdline: &str) -> bool {
    find_definition(kind).is_some_and(|adapter| adapter.is_untracked_frontend(cmdline))
}

fn turn_lifecycle_gap(
    readiness: TurnLifecycleReadiness,
    need: TurnLifecycleNeed,
) -> Option<&'static str> {
    match need {
        TurnLifecycleNeed::None => None,
        TurnLifecycleNeed::Required => match readiness {
            TurnLifecycleReadiness::Ready => None,
            TurnLifecycleReadiness::Unavailable { reason } => Some(reason),
        },
    }
}

/// One-line fix for an installed-but-untrusted hook set, shared by hook
/// preflights, the `rimz start` notice, and `rimz doctor`.
pub fn hook_trust_fix(kind: &str) -> String {
    registry::find_definition(kind).map_or_else(
        || format!("run /hooks inside {kind} and trust the RimZ hooks"),
        |adapter| adapter.hook_trust_fix(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    mod not_tracked;

    #[test]
    fn added_directories_allow_undecided_and_home_without_starting_there() {
        let home = tempfile::tempdir().unwrap();
        let sub = home.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let login_env = BTreeMap::from([
            ("HOME".into(), home.path().display().to_string()),
            (
                "RIMZ_CLAUDE_CONFIG".into(),
                home.path().join("claude.json").display().to_string(),
            ),
        ]);
        for kind in ["claude", "codex", "qoder"] {
            for dir in [home.path(), sub.as_path()] {
                let result = preflight_launch_dir(
                    definition_by_kind(kind).unwrap(),
                    dir,
                    None,
                    &login_env,
                    LaunchDirMode::Added,
                );
                assert!(result.is_ok(), "{kind}: {result:?}");
            }
        }
    }

    #[test]
    fn unattended_home_refuses_every_builtin() {
        let home = tempfile::tempdir().unwrap();
        let login_env = BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
        let mode = LaunchDirMode::Supervised;
        for adapter in registry::BUILTINS {
            assert!(
                matches!(
                    preflight_launch_dir(adapter, home.path(), None, &login_env, mode),
                    Err(LaunchDirRefusal::Home { dir }) if dir == home.path()
                ),
                "{} {mode:?} must refuse home",
                adapter.spec().kind
            );
        }
    }

    #[test]
    fn unattended_home_refuses_canonical_aliases() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let alias = root.path().join("alias");
        std::fs::create_dir(&home).unwrap();
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        let adapter = definition_by_kind("claude").unwrap();
        for (cwd, home) in [(&alias, &home), (&home, &alias), (&home.join("."), &home)] {
            let login_env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
            assert!(matches!(
                preflight_launch_dir(adapter, cwd, None, &login_env, LaunchDirMode::Supervised),
                Err(LaunchDirRefusal::Home { .. })
            ));
        }
    }

    #[test]
    fn unattended_home_allows_subdirectories_and_missing_home() {
        let home = tempfile::tempdir().unwrap();
        let sub = home.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let mode = LaunchDirMode::Supervised;
        for adapter in registry::BUILTINS {
            let mut login_env =
                BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
            assert!(!matches!(
                preflight_launch_dir(adapter, &sub, Some(home.path()), &login_env, mode),
                Err(LaunchDirRefusal::Home { .. })
            ));
            login_env.remove("HOME");
            assert!(!matches!(
                preflight_launch_dir(adapter, home.path(), None, &login_env, mode),
                Err(LaunchDirRefusal::Home { .. })
            ));
            login_env.insert("HOME".into(), String::new());
            assert!(!matches!(
                preflight_launch_dir(adapter, home.path(), None, &login_env, mode),
                Err(LaunchDirRefusal::Home { .. })
            ));
        }
    }

    #[test]
    fn unattended_home_refuses_even_when_codex_trusts_it() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        let mut table = toml::Table::new();
        table.insert(
            "projects".into(),
            toml::Value::Table(toml::Table::from_iter([(
                home.path().display().to_string(),
                toml::Value::Table(toml::Table::from_iter([(
                    "trust_level".into(),
                    toml::Value::String("trusted".into()),
                )])),
            )])),
        );
        std::fs::write(&config, toml::to_string(&table).unwrap()).unwrap();
        let login_env = BTreeMap::from([
            ("HOME".into(), home.path().display().to_string()),
            ("RIMZ_CODEX_CONFIG".into(), config.display().to_string()),
        ]);
        let adapter = definition_by_kind("codex").unwrap();
        assert!(matches!(
            adapter.folder_trust(home.path(), None, &login_env),
            Some(FolderTrust::Decided)
        ));
        assert!(matches!(
            preflight_launch_dir(
                adapter,
                home.path(),
                None,
                &login_env,
                LaunchDirMode::Supervised
            ),
            Err(LaunchDirRefusal::Home { .. })
        ));
    }

    #[test]
    fn adapter_hook_trust_fix_preserves_codex_instructions() {
        let codex = registry::definition_by_kind("codex").unwrap();
        assert_eq!(
            codex.hook_trust_fix(),
            "run /hooks inside codex and trust the RimZ hooks"
        );
        assert_eq!(hook_trust_fix("codex"), codex.hook_trust_fix());
    }

    #[test]
    fn hook_trust_choice_requires_provider_opt_in() {
        struct Unregistered;
        impl capabilities::CoreCapability for Unregistered {
            fn spec(&self) -> &'static AgentSpec {
                unreachable!("the default choice does not need a provider spec")
            }
        }
        impl capabilities::InstallationCapability for Unregistered {}
        assert_eq!(
            capabilities::InstallationCapability::hook_trust_choice(&Unregistered),
            None
        );
        assert_eq!(
            registry::definition_by_kind("hermes")
                .unwrap()
                .hook_trust_choice(),
            Some("answer y to each RimZ hook prompt")
        );
        assert_eq!(
            registry::definition_by_kind("codex")
                .unwrap()
                .hook_trust_choice(),
            Some("choose \"Trust all and continue\"")
        );
    }

    fn local_context_refresh_ctx(
        prior_transcript_stat: Option<&TranscriptStat>,
    ) -> LocalContextRefreshCtx<'_> {
        static LOGIN_ENV: BTreeMap<String, String> = BTreeMap::new();
        LocalContextRefreshCtx {
            open_permission_since: None,
            prior_permission_settle: None,
            login_env: &LOGIN_ENV,
            agent_id: "session",
            model_hint: None,
            prior_session_name: None,
            prior_model_display_name: None,
            current_transcript_path: None,
            prior_transcript_path: None,
            prior_transcript_stat,
            prior_spend_fold: None,
            prior_model_context_limits_key: None,
            shared_pricing_cache_path: Path::new("pricing.json"),
        }
    }

    fn spend_entry(key: Option<(&str, &str)>, input: u64, cost_usd: f64) -> spending::CachedEntry {
        spending::CachedEntry {
            input,
            cost_usd,
            message_id: key.map(|(message_id, _)| message_id.into()),
            request_id: key.map(|(_, request_id)| request_id.into()),
            ..spending::CachedEntry::default()
        }
    }

    #[test]
    fn local_spend_fold_replaces_richer_duplicates_and_keeps_keyless_rows() {
        let entries = [
            spend_entry(Some(("message-1", "request-1")), 10, 1.0),
            spend_entry(Some(("message-1", "request-1")), 12, 2.0),
            spend_entry(Some(("message-1", "request-1")), 12, 3.0),
            spend_entry(None, 4, 4.0),
            spend_entry(None, 5, 5.0),
            spend_entry(Some(("message-2", "request-2")), 6, 6.0),
        ];
        let mut fold = LocalSpendFold::default();

        fold.absorb(&entries);

        assert_eq!(fold.input, 27);
        assert_eq!(fold.total_usd, 17.0);
        assert_eq!(
            fold.last_requests
                .first()
                .and_then(|request| request.key.as_ref()),
            Some(&("message-2".to_owned(), Some("request-2".to_owned())))
        );
    }

    #[test]
    fn local_spend_fold_resume_replays_legacy_and_truncated_folds() {
        let legacy = LocalSpendFold {
            cursor: spending::SpendCursor::new(10),
            input: 99,
            ..LocalSpendFold::default()
        };
        assert_eq!(
            LocalSpendFold::resume(Some(&legacy), 10),
            LocalSpendFold::default()
        );

        let mut current = LocalSpendFold::default();
        current.absorb(&[spend_entry(Some(("message-1", "request-1")), 10, 1.0)]);
        current.cursor.offset = 10;
        assert_eq!(LocalSpendFold::resume(Some(&current), 10), current);
        assert_eq!(
            LocalSpendFold::resume(Some(&current), 9),
            LocalSpendFold::default()
        );

        let mut empty = LocalSpendFold::default();
        empty.absorb(&[]);
        empty.cursor.offset = 10;
        assert_eq!(LocalSpendFold::resume(Some(&empty), 10), empty);
    }

    #[test]
    fn local_spend_fold_tracks_unpriced_reprice_trigger_and_wire_shape() {
        let mut clean = LocalSpendFold::default();
        clean.record_pricing(false, Some("build-1"));
        assert!(!clean.has_unpriced());
        assert!(!clean.needs_reprice(None));
        assert!(!clean.needs_reprice(Some("build-1")));
        assert!(!clean.needs_reprice(Some("build-2")));
        let clean_json = serde_json::to_value(&clean).unwrap();
        assert!(clean_json.get("unpriced").is_none());
        assert!(clean_json.get("book_fingerprint").is_none());

        // Embedded-snapshot fallback (`None`) compares as a value, so `None` -> `Some` triggers.
        let mut fallback = LocalSpendFold::default();
        fallback.record_pricing(true, None);
        assert!(fallback.has_unpriced());
        assert!(!fallback.needs_reprice(None));
        assert!(fallback.needs_reprice(Some("build-1")));
        let fallback_json = serde_json::to_value(&fallback).unwrap();
        assert_eq!(fallback_json["unpriced"], serde_json::json!(true));
        assert!(fallback_json.get("book_fingerprint").is_none());

        // A resumed suffix with no new unknown models keeps the earlier unpriced marker.
        let mut seeded = LocalSpendFold::default();
        seeded.record_pricing(true, Some("build-1"));
        seeded.record_pricing(false, Some("build-1"));
        assert!(seeded.has_unpriced());
        assert!(!seeded.needs_reprice(Some("build-1")));
        assert!(seeded.needs_reprice(Some("build-2")));
        assert!(seeded.needs_reprice(None));

        let round_trip: LocalSpendFold =
            serde_json::from_str(&serde_json::to_string(&seeded).unwrap()).unwrap();
        assert_eq!(round_trip, seeded);

        // Persisted folds from older binaries deserialize without the new keys.
        let legacy: LocalSpendFold =
            serde_json::from_str(r#"{"cursor":{"offset":42},"total_usd":1.25}"#).unwrap();
        assert!(!legacy.has_unpriced());
        assert!(!legacy.needs_reprice(Some("build-1")));
    }

    #[test]
    fn transcript_stat_from_path_preserves_metadata() {
        let root = tempfile::TempDir::new().unwrap();
        let path = root.path().join("transcript.jsonl");
        std::fs::write(&path, b"hello").unwrap();

        let stat = TranscriptStat::from_path(&path).unwrap();

        assert_eq!(stat.len, 5);
        assert!(stat.mtime_secs >= 0);
        assert!(stat.mtime_nanos < 1_000_000_000);
        assert_eq!(stat.companion, None);
    }

    #[test]
    fn changed_transcript_accepts_stat_without_prior() {
        let stat = TranscriptStat::default();

        assert_eq!(
            local_context_refresh_ctx(None).changed_transcript(stat),
            Some(stat)
        );
    }

    #[test]
    fn changed_transcript_accepts_changed_stat() {
        let prior = TranscriptStat::default();
        let changed = TranscriptStat {
            len: 1,
            ..TranscriptStat::default()
        };

        assert_eq!(
            local_context_refresh_ctx(Some(&prior)).changed_transcript(changed),
            Some(changed)
        );
    }

    #[test]
    fn changed_transcript_rejects_equal_stat() {
        let stat = TranscriptStat::default();

        assert_eq!(
            local_context_refresh_ctx(Some(&stat)).changed_transcript(stat),
            None
        );
    }

    #[test]
    fn turn_lifecycle_gap_checks_readiness_when_required() {
        let ready = TurnLifecycleReadiness::Ready;
        let unavailable = TurnLifecycleReadiness::Unavailable {
            reason: "no lifecycle signal",
        };

        assert_eq!(turn_lifecycle_gap(ready, TurnLifecycleNeed::None), None);
        assert_eq!(turn_lifecycle_gap(ready, TurnLifecycleNeed::Required), None);
        assert_eq!(
            turn_lifecycle_gap(unavailable, TurnLifecycleNeed::None),
            None
        );
        assert_eq!(
            turn_lifecycle_gap(unavailable, TurnLifecycleNeed::Required),
            Some("no lifecycle signal")
        );
    }

    #[test]
    fn preflight_hooks_turn_lifecycle_pins_every_builtin() {
        let env = BTreeMap::new();
        let mut unsupported = Vec::new();
        for adapter in registry::BUILTINS {
            let kind = adapter.spec().kind;
            for need in [TurnLifecycleNeed::None, TurnLifecycleNeed::Required] {
                if let Err(HookPreflightErr::TurnLifecycleUnsupported { reason }) =
                    preflight_hooks(adapter, &env, need)
                {
                    unsupported.push((kind, need, reason));
                }
            }
        }
        unsupported.sort_unstable_by_key(|(kind, _, _)| *kind);
        assert_eq!(unsupported, []);
    }

    #[test]
    fn config_key_occurrences_and_remove_leave_other_keys() {
        let matcher = PresetArgMatcher::ConfigKey {
            flags: vec!["-c".to_owned(), "--config".to_owned()],
            key: "k".to_owned(),
        };
        let mut argv: Vec<String> = ["-c", "k=v", "--config=k=v2", "-c", "other=1"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let occurrences = matcher.occurrences(&argv);
        assert_eq!(
            occurrences,
            vec![
                PresetArgOccurrence {
                    argv_range: 0..2,
                    value: "v".to_owned(),
                },
                PresetArgOccurrence {
                    argv_range: 2..3,
                    value: "v2".to_owned(),
                },
            ]
        );
        assert_eq!(occurrences[0].written(&argv), "-c k=v");
        assert_eq!(occurrences[1].written(&argv), "--config=k=v2");

        matcher.remove_occurrences(&mut argv);
        assert_eq!(argv, vec!["-c", "other=1"]);

        let nested = PresetArgMatcher::ConfigKey {
            flags: vec!["-c".to_owned(), "-c=ns".to_owned()],
            key: "k".to_owned(),
        };
        let nested_argv = vec!["-c=ns=k=v".to_owned()];
        assert_eq!(
            nested.occurrences(&nested_argv),
            vec![PresetArgOccurrence {
                argv_range: 0..1,
                value: "v".to_owned(),
            }]
        );
    }
}
