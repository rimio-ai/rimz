//! Qwen Code hook, context, account, and spend adapter.

mod account;
mod alibaba_usage;
mod ask;
mod install;
mod payloads;
mod process;
mod selection;
mod settings;
mod spend;
mod statusline;

use crate::agents::capabilities::*;
use crate::agents::context::reading::{
    CallSplit, ChannelReadingShape, ContextReading, ContextReadingShape, Occupancy,
    OccupancyMeasure, positive_window,
};
use std::collections::BTreeMap;

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;

use self::install::MANAGED_SOURCE;
use self::payloads::{
    QwenStopError, parse_compact, parse_session_start, parse_stop, parse_stop_failure,
    parse_subagent, parse_tool_use, parse_user_prompt_submit,
};
use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, ConcernCoverage, CoverageAnnotations,
    DecoderObservations, HookContextReply, HookCoverage, HookInstallSupport, LifecycleAnnotations,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, ThreadKey, ToolClassification,
    TurnLifecycleReadiness, UserCoverage,
};
use super::hook_types::{BackgroundTask, HookEventSpec, SessionSource, decode_catalog_hook};
use super::lifecycle::{AskKind, LifecycleSignal, ToolEffect};
use super::observation::{payload_has_context_observation, payload_total_tokens};
use super::pricing::PriceBook;
use super::transcript::{TranscriptMessage, TranscriptRole};
use super::{
    AgentLifecycleObservation, AgentTurnError, HookOutput, HookRouting, Result, RootIdentity,
    SanitizedPrompt, SessionOrigin, SubagentIdentity, TurnErrorClass, non_empty_trimmed,
    optional_payload_string, resolve_root_identity, resolve_subagent_identity,
    sanitize_user_prompt, stop_payload_errored,
};
#[cfg(test)]
use crate::agents::PermissionMode;

static QWEN_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "qwen",
    aliases: &[],
    display_name: "Qwen Code",
    bin_names: &["qwen"],
    bin_identity: None,
    brand: Brand {
        emblem: None,
        color: 99,
        color_rgb: (0x61, 0x5c, 0xed),
    },
    plan_label: PlanLabel::TitleCaseOnly,
    plan_capacities: None,
    expected_windows: &[],
    tools: ToolClassification {
        input_key: None,
        mutating: &[
            "edit",
            "write_file",
            "notebook_edit",
            "replace",
            "run_shell_command",
            "save_memory",
        ],
        editing: &["edit", "write_file", "notebook_edit", "replace"],
        blocking: &[
            ("exit_plan_mode", AskKind::PlanApproval),
            ("ask_user_question", AskKind::Question),
        ],
    },
    capabilities: Capabilities {
        turn_lifecycle: TurnLifecycleReadiness::Ready,
        native_signals: NativeLifecycleSignals {
            turn_started: true,
            turn_ended: true,
            tool_used: true,
            awaiting_input: true,
            compaction_ended: true,
        },
        observes_compaction: true,
        reads_live_context: true,
        context_reading: ContextReadingShape::PerChannel {
            push: ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput),
            hook_observed: ChannelReadingShape::OccupancyOnly(OccupancyMeasure::CallInput),
            mod_report: ChannelReadingShape::None,
            local: ChannelReadingShape::None,
            lifecycle: ChannelReadingShape::Call,
        },
        hook_install: HookInstallSupport::Managed,
        authoritative_account_spend: false,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Replace,
        account_login_surface: true,
        hook_context: Some(HookContextReply::HookSpecificOutput { event_name: true }),
        prompt_context: false,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: false,
        context_lags_compaction: false,
        lifecycle_reports_fill: false,
        registers_lazily: false,
        reports_start_on_resume: false,
        local_session_discovery: LocalSessionDiscovery::Unsupported,
        daemon_hooked_sessions: false,
        transcript_origin_override: false,
        direct_account_usage: true,
        same_pane_session: super::SamePaneSessionPolicy::KeepPrimary,
        remote_control: RemoteControlCapability {
            pane_sessions: false,
            background_sessions: false,
        },
        request_start_record: RequestStartRecord::Unrecorded,
        allows_scenario_set_model: true,
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: false,
            permission_tool: true,
            plan_body: true,
            plan_approval_ask: true,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: false,
            session_end_reason: false,
            request_retry: false,
            native_child_lifecycle: true,
            native_child_outcome: false,
            native_child_cost: false,
            background_shells: false,
            background_scripts: false,
        },
    },
    coverage: QWEN_COVERAGE,
    user_coverage: QWEN_USER_COVERAGE,
    lifecycle_hooks: QWEN_LIFECYCLE_HOOKS,
    default_context_window: None,
    // Qwen routes across multiple provider protocols, each with its own model
    // catalog. Preserve the model selected in Qwen settings unless a RimZ
    // profile explicitly supplies `--model`.
    default_model: None,
    process_names: &["qwen", "node"],
    extra_bin_dirs: &[],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        picker: Some(&["qwen", "--resume"]),
        definitions: crate::agents::definition::DefinitionSpec {
            home_series: Some("Qwen"),
            ..crate::agents::definition::DefinitionSpec::EMPTY
        },
        program: Some("qwen"),
        fixed_args: &[],
        prompt: super::PromptStyle::Flag("-i"),
        resume: Some(super::SessionCommand {
            before_id: &["qwen", "--resume"],
            after_id: &[],
        }),
        fork: Some(super::SessionCommand {
            before_id: &["qwen", "--resume"],
            after_id: &["--fork-session"],
        }),
        permission: super::LaunchPermissionArgs {
            ask: &["--approval-mode", "default"],
            auto: &["--approval-mode", "auto-edit"],
            yolo: &["--approval-mode", "yolo"],
            plan: &["--approval-mode", "plan"],
            auto_approve: super::AutoApproveSupport::RunsAsYolo,
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: Some("--max-session-turns"),
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Unsupported,
            model: Some(super::StaticPresetMatcher::Flag(&["--model"])),
            system_prompt_file: Some(super::StaticPresetMatcher::EnvPathVar("QWEN_SYSTEM_MD")),
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: None,
        compact: Some(super::CompactRecipe {
            token: "/compress",
            guidance: super::CompactGuidance::Bare,
            continuation: super::CompactContinuation::SeparatePrompt,
            mid_turn: super::CompactMidTurn::InterruptThenCommand,
        }),
    },
};

const QWEN_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "SessionStart/UserPromptSubmit/Stop/StopFailure",
    },
    permission: ConcernCoverage::Wired {
        via: "PermissionRequest",
    },
    plan_approval: ConcernCoverage::Wired {
        via: "PermissionRequest + PreToolUse:exit_plan_mode",
    },
    user_question: ConcernCoverage::Wired {
        via: "PermissionRequest + PreToolUse:ask_user_question",
    },
    answer: ConcernCoverage::Unsupported {
        reason: "native dialog answering not wired; answer in the pane",
    },
    compaction: ConcernCoverage::Wired {
        via: "PreCompact/PostCompact/SessionStart:compact",
    },
    subagents: ConcernCoverage::Wired {
        via: "SubagentStart/SubagentStop",
    },
    launch_reminders: ConcernCoverage::Wired {
        via: "--append-system-prompt",
    },
    background_parking: ConcernCoverage::Wired {
        via: "Stop.background_tasks/crons",
    },
    background_shells: ConcernCoverage::Unsupported {
        reason: "Stop.background_tasks carries shells, but they are not mapped yet",
    },
    session_end: ConcernCoverage::Wired { via: "SessionEnd" },
    idle_notification: ConcernCoverage::Wired {
        via: "Notification audit hook",
    },
    context_usage: ConcernCoverage::Wired {
        via: "transcript tail/statusline",
    },
    realtime_cost: ConcernCoverage::Partial {
        via: "statusline model metrics and priced transcript tokens",
        gap: "multi-provider billing; sidechain branch pruning is not reconstructed; off-book models cost $0",
    },
    rich_context: ConcernCoverage::Wired { via: "statusline" },
    hook_install: ConcernCoverage::Wired {
        via: "~/.qwen/settings.json",
    },
    account_spend: ConcernCoverage::Partial {
        via: "effective provider credentials/Alibaba quota/transcripts",
        gap: "multi-provider billing; sidechain branch pruning is not reconstructed; Alibaba quota is experimental and display-only; other subscription metering is unknown",
    },
    tool_stats: ConcernCoverage::Unsupported {
        reason: "tool statistics are not integrated for this adapter",
    },
    remote_control: ConcernCoverage::Unsupported {
        reason: "ACP/daemon mode is outside the pane-first adapter",
    },
};

const QWEN_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "the card tracks the session from start through every turn to close",
    },
    live: CapabilityLevel::Partial {
        shows: "context fill, token counts, and a priced dollar figure mid-turn",
        limit: "off-book models price at zero and multi-provider billing stays unmodeled",
    },
    history: CapabilityLevel::Partial {
        shows: "past sessions read end to end, with per-turn tokens and dollars",
        limit: "multi-provider billing is unmodeled and pruned sidechain branches stay uncounted",
    },
    account: CapabilityLevel::Partial {
        shows: "provider identity and Alibaba Coding Plan usage windows",
        limit: "the quota is experimental and display-only, and other providers report nothing",
    },
    ask: CapabilityLevel::Full {
        note: "permission prompts, plan approvals, and questions all reach rimz asks",
    },
    subagents: CapabilityLevel::Full {
        note: "children nest live under the parent card with name, task, and tokens",
    },
};

const QWEN_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
    registered: HookCoverage::Native {
        event: "SessionStart",
    },
    turn_started: HookCoverage::Native {
        event: "UserPromptSubmit",
    },
    turn_ended: HookCoverage::Native { event: "Stop" },
    tool_used: HookCoverage::Native {
        event: "PostToolUse",
    },
    awaiting_input: HookCoverage::Native {
        event: "PermissionRequest",
    },
    subagent_started: HookCoverage::Native {
        event: "SubagentStart",
    },
    subagent_stopped: HookCoverage::Native {
        event: "SubagentStop",
    },
    compacting: HookCoverage::Native {
        event: "PreCompact",
    },
    compaction_ended: HookCoverage::Native {
        event: "PostCompact",
    },
    ended: HookCoverage::Native {
        event: "SessionEnd",
    },
    lost: HookCoverage::Derived {
        via: "rimz exec wrapper",
        gap: "native hooks do not report mux-session death",
    },
};

const QWEN_HOOK_TIMEOUT_SECS: u64 = 2;
const QWEN_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle("SessionStart", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle("SessionEnd", r#"{"session_id":"sess-1"}"#).session_ended(),
    HookEventSpec::lifecycle("UserPromptSubmit", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle("Stop", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle("StopFailure", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle("Notification", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::blocking(
        "PreToolUse",
        r#"{"tool_name":"ask_user_question","tool_use_id":"ask-1"}"#,
        AskKind::Question,
    )
    .with_matcher("ask_user_question|exit_plan_mode")
    .synchronous()
    .with_lifecycle_fallback(),
    HookEventSpec::blocking(
        "PermissionRequest",
        r#"{"tool_name":"run_shell_command"}"#,
        AskKind::Permission,
    )
    .synchronous()
    .with_lifecycle_fallback(),
    HookEventSpec::lifecycle("PostToolUse", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle("PostToolUseFailure", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle(
        "SubagentStart",
        r#"{"session_id":"parent","agent_id":"child","agent_type":"review"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "SubagentStop",
        r#"{"session_id":"parent","agent_id":"child","agent_type":"review"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("PreCompact", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle("PostCompact", r#"{"session_id":"sess-1"}"#),
];
const RIMZ_HOOK_COMMAND: &str = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source qwen";
const RIMZ_HOOK_MARKER: &str = "rimz hooks feed --source qwen";
const STATUS_LINE_COMMAND: &str = "RIMZ_AGENT_PID=$PPID exec rimz statusline feed --source qwen";
const RIMZ_STATUS_LINE_MARKER: &str = "rimz statusline feed --source qwen";
const STATUS_LINE: super::managed_statusline::ManagedStatusLineSpec =
    super::managed_statusline::ManagedStatusLineSpec {
        key_path: &["ui", "statusLine"],
        command: STATUS_LINE_COMMAND,
        command_marker: RIMZ_STATUS_LINE_MARKER,
        rendering_options: super::managed_statusline::RenderingOptions::All,
        wrap_policy: super::managed_statusline::WrapPolicy::CommandMode,
        required_for_install: true,
    };

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct QwenAdapter;

fn qwen_lifecycle(
    adapter: &QwenAdapter,
    event_name: &str,
    payload: &Value,
) -> Option<AgentLifecycleObservation> {
    let signal = lifecycle_signal(adapter.spec(), event_name, payload)?;
    let (agent_id, parent_agent_id) = observation_identity(event_name, payload)?;
    let transcript_path = optional_payload_string(payload, &["transcript_path"]);
    let subagent =
        matches!(event_name, "SubagentStart" | "SubagentStop").then(|| parse_subagent(payload));
    let subagent_meta = subagent.as_ref().and_then(|child| {
        payloads::read_subagent_meta(
            transcript_path.as_deref()?,
            child.common.common.session_id.as_deref()?,
            child.common.agent_id.as_deref()?,
        )
    });
    let usage = matches!(event_name, "SessionStart" | "Stop")
        .then(|| transcript_path.as_deref().map(usage_from_transcript))
        .flatten()
        .unwrap_or_default();
    let start = (event_name == "SessionStart").then(|| parse_session_start(payload));
    let stop = (event_name == "Stop").then(|| parse_stop(payload));
    let transcript_is_current = stop.as_ref().is_none_or(|stop| {
        match (stop.prompt_id.as_deref(), usage.prompt_id.as_deref()) {
            (Some(stopped), Some(recorded)) => stopped == recorded,
            _ => stop
                .input_tokens
                .is_none_or(|prompt| usage.prompt_tokens == Some(prompt)),
        }
    });
    let accepted_usage = transcript_is_current.then_some(&usage);
    let mut observation =
        AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
    observation.parent_agent_id = parent_agent_id;
    observation.transcript_path = transcript_path;
    observation.launch.model = start
        .as_ref()
        .and_then(|value| value.common.model.clone())
        .or_else(|| optional_payload_string(payload, &["model"]))
        .or_else(|| accepted_usage.and_then(|usage| usage.model.clone()))
        .or_else(|| {
            subagent_meta
                .as_ref()
                .and_then(|meta| meta.persisted_cli_flags.model.as_deref())
                .and_then(non_empty_trimmed)
        })
        .map(|model| statusline::strip_provider_decoration(&model).to_owned())
        .filter(|model| !model.is_empty());
    observation.prompt = (event_name == "UserPromptSubmit")
        .then(|| parse_user_prompt_submit(payload))
        .and_then(|value| {
            SanitizedPrompt::new(value.submitted_prompt.as_deref())
                .or_else(|| SanitizedPrompt::new(value.prompt.as_deref()))
        });
    observation.task = if let Some(subagent) = &subagent {
        subagent.common.agent_type.clone().or_else(|| {
            subagent_meta.as_ref().and_then(|meta| {
                meta.agent_type
                    .as_deref()
                    .and_then(non_empty_trimmed)
                    .or_else(|| meta.subagent_name.as_deref().and_then(non_empty_trimmed))
            })
        })
    } else {
        sanitize_user_prompt(optional_payload_string(payload, &["task"]).as_deref())
    };
    observation.description = usage.title.clone().or_else(|| {
        subagent_meta
            .as_ref()
            .and_then(|meta| meta.description.as_deref())
            .and_then(non_empty_trimmed)
    });
    let context_window = stop
        .as_ref()
        .and_then(|value| value.context_limit)
        .or_else(|| accepted_usage.and_then(|usage| usage.context_window));
    let stop_pct = stop
        .as_ref()
        .and_then(|value| value.context_usage)
        .filter(|ratio| ratio.is_finite())
        .map(|ratio| (ratio * 100.0).clamp(0.0, 100.0));
    let companion = stop_pct.filter(|_| positive_window(context_window).is_none());
    let explicit_total = payload_total_tokens(payload, None);
    let stop_input = stop.as_ref().and_then(|value| value.input_tokens);
    let accepted_call = accepted_usage.and_then(|usage| {
        CallSplit::new(
            usage.fresh_input_tokens,
            None,
            usage.cache_read_input_tokens,
            usage.output_tokens,
        )
    });
    let fresh_zero = accepted_usage.is_some_and(|usage| usage.fresh_zero);
    observation.usage = if let Some(explicit) = explicit_total {
        super::AgentUsageSummary::from_reading(
            ContextReading::occupancy_only(
                Occupancy::tokens(explicit),
                OccupancyMeasure::ProviderFigure,
                Timestamp::UNIX_EPOCH,
            )
            .with_optional_companion_percent(companion),
        )
    } else if let Some(call) = accepted_call {
        super::AgentUsageSummary::from_reading(
            ContextReading::from_call(call, Timestamp::UNIX_EPOCH)
                .with_optional_companion_percent(companion),
        )
    } else if let Some(total) = stop_input {
        super::AgentUsageSummary::from_reading(
            ContextReading::occupancy_only(
                Occupancy::tokens(total),
                OccupancyMeasure::ProviderFigure,
                Timestamp::UNIX_EPOCH,
            )
            .with_optional_companion_percent(companion),
        )
    } else if let Some(occ) = stop_pct.and_then(Occupancy::percent) {
        super::AgentUsageSummary::from_reading(ContextReading::occupancy_only(
            occ,
            OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        ))
    } else if fresh_zero {
        super::AgentUsageSummary::from_reading(
            ContextReading::occupancy_only(
                Occupancy::tokens(0),
                OccupancyMeasure::ProviderFigure,
                Timestamp::UNIX_EPOCH,
            )
            .with_optional_companion_percent(companion),
        )
    } else if !transcript_is_current || usage.compressed {
        super::AgentUsageSummary::cleared()
    } else {
        super::AgentUsageSummary::default()
    }
    .with_context_window(context_window);
    if event_name == "SessionStart"
        && start.as_ref().is_some_and(|value| {
            matches!(value.source, SessionSource::Startup | SessionSource::Clear)
        })
    {
        observation.origin = Some(SessionOrigin::Fresh);
    }
    Some(observation)
}

impl crate::agents::capabilities::CoreCapability for QwenAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &QWEN_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        use super::{AgentHookClass, ClassificationSample};
        let mut samples = super::hook_types::catalog_classification_corpus(QWEN_HOOKS);
        samples.push(ClassificationSample::new(
            "PermissionRequest",
            serde_json::json!({"session_id":"sess-1","tool_name":"ask_user_question"}),
            AgentHookClass::AwaitingUser,
            Some(AskKind::Question),
        ));
        samples.push(ClassificationSample::new(
            "PermissionRequest",
            serde_json::json!({"session_id":"sess-1","tool_name":"exit_plan_mode"}),
            AgentHookClass::AwaitingUser,
            Some(AskKind::PlanApproval),
        ));
        samples.push(ClassificationSample::new(
            "PreToolUse",
            serde_json::json!({"session_id":"sess-1","tool_name":"exit_plan_mode","tool_use_id":"plan-1"}),
            AgentHookClass::AwaitingUser,
            Some(AskKind::PlanApproval),
        ));
        samples.push(ClassificationSample::new(
            "PreToolUse",
            serde_json::json!({"session_id":"sess-1","tool_name":"run_shell_command","tool_use_id":"shell-1"}),
            AgentHookClass::Lifecycle,
            None,
        ));
        super::AdapterConformance {
            classification: samples,
            spend: Some(super::SpendFixture {
                session_id: "sess-1",
                file_name: "sess-1.jsonl",
                body: super::SpendFixtureBody::Jsonl(
                    r#"{"uuid":"msg-1","timestamp":"2026-06-02T10:00:00Z","type":"assistant","model":"qwen3-coder-plus","usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":20,"candidatesTokenCount":10,"thoughtsTokenCount":5,"totalTokenCount":115}}"#,
                ),
            }),
            context_cost: Some(super::ContextCostFixture {
                payload: serde_json::json!({
                    "metrics": {
                        "models": {
                            "qwen3-coder-plus": {
                                "tokens": {
                                    "prompt": 100,
                                    "completion": 20,
                                    "total": 120,
                                    "cached": 30,
                                    "thoughts": 5
                                }
                            }
                        }
                    }
                }),
            }),
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::LaunchCapability for QwenAdapter {
    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn min_version(&self) -> Option<super::version::CliVersion> {
        Some(super::version::CliVersion::new(0, 25, 1))
    }

    fn version_upgrade_fix(&self) -> Option<&'static str> {
        Some("run `npm install -g @qwen-code/qwen-code@latest`")
    }

    fn launch_blocker(
        &self,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        argv: &[String],
    ) -> Option<LaunchBlocker> {
        settings::hook_blocker(cwd, env, argv)
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["QWEN_HOME"]
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        install::qwen_home_from(
            env.get("QWEN_HOME").map(std::ffi::OsStr::new),
            env.get("HOME").map(std::ffi::OsStr::new),
        )
    }

    fn skills_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        Some(self.config_home(env)?.join("skills"))
    }

    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::Frontmatter
    }

    fn append_system_text_channel(&self) -> Option<SystemTextChannel> {
        Some(SystemTextChannel::TextFlag {
            flags: vec!["--append-system-prompt".to_owned()],
        })
    }
}

impl crate::agents::capabilities::HookCapability for QwenAdapter {
    fn hook_env_keys(&self) -> &'static [&'static str] {
        &["QWEN_RUNTIME_DIR"]
    }

    fn hook_ingress(&self, pid: Option<u32>) -> super::HookIngressDecision {
        super::HookIngressDecision::Accept(super::HookIngressOwner::agent(
            pid.and_then(process::hook_owner_pid),
        ))
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        _login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let tool = matches!(event_name, "PermissionRequest" | "PreToolUse")
            .then(|| parse_tool_use(payload));
        let ask_kind = match event_name {
            "PermissionRequest" => Some(
                self.spec()
                    .blocking_tool_kind(tool.as_ref().and_then(|tool| tool.tool_name.as_deref()))
                    .unwrap_or(AskKind::Permission),
            ),
            "PreToolUse" => self
                .spec()
                .blocking_tool_kind(tool.as_ref().and_then(|tool| tool.tool_name.as_deref())),
            _ => None,
        };
        let mut decoded = decode_catalog_hook(QWEN_HOOKS, event_name, ask_kind);
        decoded.set_routing(
            HookRouting::split(
                optional_payload_string(payload, &["session_id", "agent_id"]).map(Into::into),
                optional_payload_string(payload, &["session_id"]).map(Into::into),
            )
            .with_worktree(optional_payload_string(payload, &["worktree_path", "cwd"])),
        );
        let questions = tool
            .as_ref()
            .and_then(|tool| {
                ask::question_detail(tool.tool_name.as_deref()?, tool.tool_input.as_ref()?)
            })
            .unwrap_or_default();
        let ask_detail = questions
            .first()
            .and_then(|question| question.question.lines().next().map(ToOwned::to_owned))
            .or_else(|| {
                matches!(event_name, "PermissionRequest" | "PreToolUse")
                    .then(|| super::question::permission_detail(payload))
                    .flatten()
            });
        decoded.set_ask(questions, ask_detail);
        decoded.set_plan_body(tool.as_ref().and_then(|tool| {
            ask::plan_body(tool.tool_name.as_deref()?, tool.tool_input.as_ref()?)
        }));
        if event_name == "StopFailure" {
            let failure = parse_stop_failure(payload);
            let label = failure
                .last_assistant_message
                .as_deref()
                .and_then(crate::agents::context::cap_turn_error_label);
            let verdict = match failure.error {
                QwenStopError::RateLimit => Some(TurnErrorClass::PausedRateLimit),
                QwenStopError::ServerError => Some(TurnErrorClass::PausedOverloaded),
                QwenStopError::LoopDetected => Some(TurnErrorClass::Failed),
                _ => None,
            };
            decoded.set_turn_error(Some(AgentTurnError::classified(
                Timestamp::now(),
                label,
                verdict,
            )));
        }
        if payload_has_context_observation(payload) {
            decoded.set_observed_context(self.observe_context(self.spec().kind, payload));
        }
        decoded.set_final_message(
            optional_payload_string(payload, &["last_assistant_message", "assistant_message"])
                .as_deref()
                .and_then(non_empty_trimmed),
        );
        if let Some(observation) = qwen_lifecycle(self, event_name, payload) {
            decoded.attach_lifecycle(observation);
        }
        Ok(decoded)
    }
}

impl crate::agents::capabilities::InstallationCapability for QwenAdapter {
    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&MANAGED_SOURCE)
    }
}

impl crate::agents::capabilities::TranscriptCapability for QwenAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        parse_messages(lines)
    }

    fn stream_assistant_messages(&self, new_lines: &str) -> Vec<String> {
        parse_physical_assistant_messages(new_lines)
    }
}

impl crate::agents::capabilities::ContextCapability for QwenAdapter {
    fn observe_context(&self, source: &str, payload: &Value) -> Option<super::ContextObservation> {
        if !payload.is_object() {
            return None;
        }
        let parsed = statusline::StatuslinePayload::deserialize(payload).ok()?;
        let agent_id = parsed.session_id.clone()?;
        super::ContextObservation::new(agent_id, parsed.into_context(source, Timestamp::now()))
    }

    fn context_cost(
        &self,
        payload: &Value,
        prices: &dyn Fn() -> std::sync::Arc<super::PriceBook>,
    ) -> Option<super::AgentCost> {
        if !payload.is_object() {
            return None;
        }
        statusline::StatuslinePayload::deserialize(payload)
            .ok()?
            .cost(prices)
    }
}

impl crate::agents::capabilities::AccountCapability for QwenAdapter {
    fn has_quota_surface(&self, sub_provider: &str) -> bool {
        [
            selection::AlibabaRegion::International,
            selection::AlibabaRegion::China,
        ]
        .into_iter()
        .any(|region| region.label() == sub_provider)
    }

    fn account_label(&self, scope: &super::ProviderAccountScope) -> Option<String> {
        [
            selection::AlibabaRegion::International,
            selection::AlibabaRegion::China,
        ]
        .into_iter()
        .find(|region| region.scope() == *scope)
        .map(|region| region.account_label().to_owned())
    }

    fn probe_account(&self, login_env: &BTreeMap<String, String>) -> super::account::AccountProbe {
        account::probe(login_env)
    }
    fn probe_account_usage(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> super::AccountUsageProbe {
        match selection::resolve(login_env) {
            selection::SelectionState::Found(selection) => alibaba_usage::probe(selection),
            selection::SelectionState::LoggedOut => {
                super::AccountUsageProbe::NoCredentials(Default::default())
            }
            selection::SelectionState::Unavailable => {
                super::AccountUsageProbe::Failed(Default::default())
            }
        }
    }
    fn resolve_managed_launch(
        &self,
        cwd: &Path,
        env: &BTreeMap<String, String>,
        model: Option<&str>,
        argv: &[String],
    ) -> super::ManagedLaunchState {
        selection::resolve_managed_launch(cwd, env, model, argv)
    }
}

impl crate::agents::capabilities::SpendingCapability for QwenAdapter {
    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        spend::runtime_base(login_env).map_or_else(Vec::new, |base| {
            crate::agents::spending::SpendingSource::tree(base.join("projects"), "*/chats/*.jsonl")
        })
    }
    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&super::spending::SpendCursor>,
        prices: &PriceBook,
    ) -> super::spending::SpendParse {
        spend::parse_qwen_spend(path, resume, prices)
    }
}

fn lifecycle_signal(
    spec: &AgentSpec,
    event_name: &str,
    payload: &Value,
) -> Option<LifecycleSignal> {
    match event_name {
        "SessionStart" => Some(
            parse_session_start(payload)
                .source
                .session_start_compaction_echo(),
        ),
        "UserPromptSubmit" => {
            // Qwen fires this hook on internal continuations with an empty prompt;
            // a real user prompt always carries text.
            let prompt = parse_user_prompt_submit(payload).prompt;
            prompt
                .as_deref()
                .is_none_or(|prompt| !prompt.trim().is_empty())
                .then_some(LifecycleSignal::TurnStarted { turn_id: None })
        }
        "PostToolUse" => Some(LifecycleSignal::ToolUsed {
            effect: spec.tool_effect(payload),
            name: None,
            native_key: parse_tool_use(payload).tool_use_id,
            turn_id: None,
        }),
        "PostToolUseFailure" => Some(LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: parse_tool_use(payload).tool_use_id,
            turn_id: None,
        }),
        "PreToolUse" => {
            let tool = parse_tool_use(payload);
            spec.blocking_tool_kind(tool.tool_name.as_deref())
                .map(|kind| LifecycleSignal::AwaitingInput {
                    extra_questions: 0,
                    kind,
                    ask_id: None,
                    detail: None,
                    native_key: tool.tool_use_id,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                })
        }
        "PermissionRequest" => {
            let tool = parse_tool_use(payload);
            let kind = spec
                .blocking_tool_kind(tool.tool_name.as_deref())
                .unwrap_or(AskKind::Permission);
            let permission_tool = (kind == AskKind::Permission)
                .then(|| {
                    crate::agent_activity::ToolUse::from_parts(
                        tool.tool_name.as_deref(),
                        tool.tool_input.as_ref(),
                        payload.get("cwd").and_then(Value::as_str),
                    )
                })
                .flatten();
            Some(LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                ask_id: None,
                detail: None,
                native_key: tool.tool_use_id,
                granted_mode: None,
                permission_tool,
                plan_excerpt: None,
            })
        }
        "Stop" => {
            let stop = parse_stop(payload);
            Some(LifecycleSignal::TurnEnded {
                errored: stop_payload_errored(payload),
                parked_on_background: has_pending_work(&stop.background_tasks, &stop.crons),
                turn_id: None,
            })
        }
        "StopFailure" => Some(LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        }),
        "SubagentStart" => Some(LifecycleSignal::SubagentStarted),
        "SubagentStop" => Some(LifecycleSignal::SubagentStopped { errored: false }),
        "PreCompact" => Some(LifecycleSignal::Compacting),
        "PostCompact" => Some(LifecycleSignal::CompactionEnded {
            auto: parse_compact(payload).trigger.auto_flag(),
            failed: false,
            echo: false,
        }),
        "SessionEnd" => Some(LifecycleSignal::Ended),
        _ => None,
    }
}

fn has_pending_work(tasks: &[BackgroundTask], crons: &[payloads::QwenCron]) -> bool {
    tasks.iter().any(BackgroundTask::is_pending)
        || crons.iter().any(|cron| {
            cron.status
                .as_deref()
                .is_none_or(|status| !matches!(status, "completed" | "failed"))
        })
}

fn observation_identity(
    event_name: &str,
    payload: &Value,
) -> Option<(
    Option<crate::ids::AgentSessionId>,
    Option<crate::ids::AgentSessionId>,
)> {
    if matches!(event_name, "SubagentStart" | "SubagentStop") {
        let child = parse_subagent(payload);
        return match resolve_subagent_identity(
            "qwen",
            event_name,
            child.common.agent_id.as_deref(),
            child.common.common.session_id.as_deref(),
            payload,
        ) {
            SubagentIdentity::Resolved {
                agent_id,
                parent_agent_id,
            } => Some((Some(agent_id), Some(parent_agent_id))),
            SubagentIdentity::Quarantined => None,
        };
    }
    match resolve_root_identity(
        "qwen",
        event_name,
        optional_payload_string(payload, &["agent_id"]).as_deref(),
        optional_payload_string(payload, &["session_id"]).as_deref(),
    ) {
        RootIdentity::Root { agent_id } => Some((agent_id, None)),
        RootIdentity::ForeignChild => None,
    }
}

/// Normalize Qwen's session JSONL into main-thread conversation messages,
/// newest last. Qwen persists the Google `Content` shape, so a `user`/`assistant`
/// record's visible text comes from its non-thought `text` parts; tool
/// call/result records, system records, and sidechain/subagent records
/// (`isSidechain` or an `agentId`) stay out of the root stream. This drives
/// complete `rimz agents history` replay. Incremental reply extraction uses
/// the physical parser below because an appended page may omit its ancestors.
fn parse_messages(lines: &str) -> Vec<TranscriptMessage> {
    payloads::fold_transcript(lines)
        .active_root()
        .filter_map(|record| {
            if record.is_sidechain == Some(true) || record.agent_id.is_some() {
                return None;
            }
            let role = match record.r#type.as_deref() {
                Some("user") if record.subtype.as_deref() == Some("mid_turn_user_message") => {
                    TranscriptRole::Steering
                }
                Some("user")
                    if record.subtype.is_none()
                        && matches!(record.provenance.as_deref(), None | Some("real_user"))
                        && record.background_turn.is_none() =>
                {
                    TranscriptRole::User
                }
                Some("assistant") => TranscriptRole::Assistant,
                _ => return None,
            };
            let text = non_empty_trimmed(&record.message.visible_text())?;
            Some(TranscriptMessage {
                role,
                at: record.timestamp.as_deref().and_then(|raw| raw.parse().ok()),
                text,
            })
        })
        .collect()
}

fn parse_physical_assistant_messages(lines: &str) -> Vec<String> {
    lines
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| serde_json::from_str::<payloads::TranscriptRecord>(line).ok())
        .filter(|record| {
            record.r#type.as_deref() == Some("assistant")
                && record.is_sidechain != Some(true)
                && record.agent_id.is_none()
        })
        .filter_map(|record| non_empty_trimmed(&record.message.visible_text()))
        .collect()
}

#[derive(Default)]
struct TranscriptUsage {
    prompt_id: Option<String>,
    prompt_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    fresh_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    model: Option<String>,
    context_window: Option<u64>,
    title: Option<String>,
    compressed: bool,
    fresh_zero: bool,
}

fn usage_from_transcript(path: &str) -> TranscriptUsage {
    let Ok(text) = std::fs::read_to_string(path) else {
        return TranscriptUsage::default();
    };
    let folded = payloads::fold_transcript(&text);
    let title = folded.latest_active_custom_title().map(ToOwned::to_owned);
    match folded.latest_active_usage() {
        payloads::LatestActiveUsage::Assistant(record) => {
            let usage = record
                .usage_metadata
                .as_ref()
                .expect("latest active assistant is filtered to records with usage metadata");
            let prompt_tokens = usage.prompt_token_count;
            // A tool result after the summarized call means the turn's final call
            // has not reached disk yet, so prompt identity cannot vouch for it.
            let awaits_final_call = folded
                .active_root()
                .rev()
                .take_while(|candidate| !std::ptr::eq(*candidate, record))
                .any(|candidate| candidate.r#type.as_deref() == Some("tool_result"));
            let prompt_id = folded
                .active_root()
                .rev()
                .skip_while(|candidate| !std::ptr::eq(*candidate, record))
                .skip(1)
                .find(|candidate| {
                    candidate.r#type.as_deref() == Some("user")
                        && candidate.subtype.as_deref() != Some("mid_turn_user_message")
                        && candidate.agent_id.is_none()
                        && candidate.is_sidechain != Some(true)
                })
                .and_then(|opener| opener.prompt_id.clone())
                .filter(|_| !awaits_final_call);
            TranscriptUsage {
                prompt_id,
                prompt_tokens,
                cache_read_input_tokens: prompt_tokens.and(usage.cached_content_token_count),
                fresh_input_tokens: prompt_tokens
                    .map(|prompt| prompt.saturating_sub(usage.cache_read())),
                output_tokens: prompt_tokens.map(|_| usage.output()),
                model: record.model.clone().filter(|value| !value.is_empty()),
                context_window: record.context_window_size,
                title,
                compressed: false,
                fresh_zero: false,
            }
        }
        payloads::LatestActiveUsage::Compressed => TranscriptUsage {
            compressed: true,
            title,
            ..TranscriptUsage::default()
        },
        payloads::LatestActiveUsage::None => TranscriptUsage {
            fresh_zero: true,
            title,
            ..TranscriptUsage::default()
        },
    }
}

// Capabilities this agent has no behavior for; every method keeps its
// default from `agents::capabilities`.
impl crate::agents::capabilities::RuntimeControlCapability for QwenAdapter {}
impl crate::agents::capabilities::SessionCapability for QwenAdapter {}

#[cfg(test)]
mod tests;
