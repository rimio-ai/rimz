//! Qwen Code hook, context, account, and spend adapter.

mod alibaba_usage;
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
    AgentSpec, Brand, Capabilities, DecoderObservations, HookContextReply, HookInstallSupport,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, ThreadKey, ToolClassification,
    TurnLifecycleReadiness,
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

enum ParsedHook {
    SessionStart(payloads::QwenSessionStart),
    UserPromptSubmit(payloads::QwenUserPromptSubmit),
    ToolUse(payloads::QwenToolUse),
    Stop(payloads::QwenStop),
    StopFailure(payloads::QwenStopFailure),
    Subagent(payloads::QwenCommon),
    PostCompact(payloads::QwenCompact),
    Other,
}

fn lifecycle_signal(
    spec: &AgentSpec,
    event_name: &str,
    payload: &Value,
    parsed: &ParsedHook,
    ask_kind: Option<AskKind>,
) -> Option<LifecycleSignal> {
    match (event_name, parsed) {
        ("SessionStart", ParsedHook::SessionStart(start)) => {
            Some(start.source.session_start_compaction_echo())
        }
        ("UserPromptSubmit", ParsedHook::UserPromptSubmit(prompt)) => prompt
            .prompt
            .as_deref()
            .is_none_or(|prompt| !prompt.trim().is_empty())
            .then_some(LifecycleSignal::TurnStarted { turn_id: None }),
        ("PostToolUse", ParsedHook::ToolUse(tool)) => Some(LifecycleSignal::ToolUsed {
            effect: spec.tool_effect(payload),
            name: None,
            native_key: tool.tool_use_id.clone(),
            turn_id: None,
        }),
        ("PostToolUseFailure", ParsedHook::ToolUse(tool)) => Some(LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: tool.tool_use_id.clone(),
            turn_id: None,
        }),
        ("PreToolUse" | "PermissionRequest", ParsedHook::ToolUse(tool)) => {
            ask_kind.map(|kind| LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                ask_id: None,
                detail: None,
                native_key: tool.tool_use_id.clone(),
                granted_mode: None,
                permission_tool: (kind == AskKind::Permission)
                    .then(|| {
                        crate::agent_activity::ToolUse::from_parts(
                            tool.tool_name.as_deref(),
                            tool.tool_input.as_ref(),
                            payload.get("cwd").and_then(Value::as_str),
                        )
                    })
                    .flatten(),
                plan_excerpt: None,
            })
        }
        ("Stop", ParsedHook::Stop(stop)) => Some(LifecycleSignal::TurnEnded {
            errored: stop_payload_errored(payload),
            parked_on_background: has_pending_work(&stop.background_tasks, &stop.crons),
            turn_id: None,
        }),
        ("StopFailure", _) => Some(LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        }),
        ("SubagentStart", _) => Some(LifecycleSignal::SubagentStarted),
        ("SubagentStop", _) => Some(LifecycleSignal::SubagentStopped { errored: false }),
        ("PreCompact", _) => Some(LifecycleSignal::Compacting),
        ("PostCompact", ParsedHook::PostCompact(compact)) => {
            Some(LifecycleSignal::CompactionEnded {
                auto: compact.trigger.auto_flag(),
                failed: false,
                echo: false,
            })
        }
        ("SessionEnd", _) => Some(LifecycleSignal::Ended),
        _ => None,
    }
}

fn observation_identity(
    event_name: &str,
    payload: &Value,
    parsed: &ParsedHook,
    session_id: Option<&str>,
    agent_id: Option<&str>,
) -> Option<(
    Option<crate::ids::AgentSessionId>,
    Option<crate::ids::AgentSessionId>,
)> {
    match parsed {
        ParsedHook::Subagent(child) => match resolve_subagent_identity(
            "qwen",
            event_name,
            child.agent_id.as_deref(),
            child.common.session_id.as_deref(),
            payload,
        ) {
            SubagentIdentity::Resolved {
                agent_id,
                parent_agent_id,
            } => Some((Some(agent_id), Some(parent_agent_id))),
            SubagentIdentity::Quarantined => None,
        },
        _ => match resolve_root_identity("qwen", event_name, agent_id, session_id) {
            RootIdentity::Root { agent_id } => Some((agent_id, None)),
            RootIdentity::ForeignChild => None,
        },
    }
}

fn qwen_lifecycle(
    signal: LifecycleSignal,
    event_name: &str,
    payload: &Value,
    parsed: &ParsedHook,
    session_id: Option<&str>,
    agent_id: Option<&str>,
) -> Option<AgentLifecycleObservation> {
    let (agent_id, parent_agent_id) =
        observation_identity(event_name, payload, parsed, session_id, agent_id)?;
    let (start, stop, subagent) = match parsed {
        ParsedHook::SessionStart(start) => (Some(start), None, None),
        ParsedHook::Stop(stop) => (None, Some(stop), None),
        ParsedHook::Subagent(child) => (None, None, Some(child)),
        _ => (None, None, None),
    };
    let transcript_path = optional_payload_string(payload, &["transcript_path"]);
    let subagent_meta = subagent.and_then(|child| {
        payloads::read_subagent_meta(
            transcript_path.as_deref()?,
            child.common.session_id.as_deref()?,
            child.agent_id.as_deref()?,
        )
    });
    let usage = matches!(event_name, "SessionStart" | "Stop")
        .then(|| transcript_path.as_deref().map(usage_from_transcript))
        .flatten()
        .unwrap_or_default();
    let transcript_is_current =
        stop.is_none_or(
            |stop| match (stop.prompt_id.as_deref(), usage.prompt_id.as_deref()) {
                (Some(stopped), Some(recorded)) => stopped == recorded,
                _ => stop
                    .input_tokens
                    .is_none_or(|prompt| usage.prompt_tokens == Some(prompt)),
            },
        );
    let accepted_usage = transcript_is_current.then_some(&usage);
    let mut observation =
        AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
    observation.parent_agent_id = parent_agent_id;
    observation.transcript_path = transcript_path;
    observation.launch.model = start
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
    observation.prompt = match parsed {
        ParsedHook::UserPromptSubmit(value) => {
            SanitizedPrompt::new(value.submitted_prompt.as_deref())
                .or_else(|| SanitizedPrompt::new(value.prompt.as_deref()))
        }
        _ => None,
    };
    observation.task = if let Some(subagent) = subagent {
        subagent.agent_type.clone().or_else(|| {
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
        .and_then(|value| value.context_limit)
        .or_else(|| accepted_usage.and_then(|usage| usage.context_window));
    let stop_pct = stop
        .and_then(|value| value.context_usage)
        .filter(|ratio| ratio.is_finite())
        .map(|ratio| (ratio * 100.0).clamp(0.0, 100.0));
    let companion = stop_pct.filter(|_| positive_window(context_window).is_none());
    let explicit_total = payload_total_tokens(payload, None);
    let stop_input = stop.and_then(|value| value.input_tokens);
    let accepted_call = accepted_usage.and_then(|usage| {
        CallSplit::new(
            usage.fresh_input_tokens,
            None,
            usage.cache_read_input_tokens,
            usage.output_tokens,
        )
    });
    let fresh_zero = accepted_usage.is_some_and(|usage| usage.fresh_zero);
    let provider_tokens = |tokens| {
        super::AgentUsageSummary::from_reading(
            ContextReading::occupancy_only(
                Occupancy::tokens(tokens),
                OccupancyMeasure::ProviderFigure,
                Timestamp::UNIX_EPOCH,
            )
            .with_optional_companion_percent(companion),
        )
    };
    observation.usage = if let Some(explicit) = explicit_total {
        provider_tokens(explicit)
    } else if let Some(call) = accepted_call {
        super::AgentUsageSummary::from_reading(
            ContextReading::from_call(call, Timestamp::UNIX_EPOCH)
                .with_optional_companion_percent(companion),
        )
    } else if let Some(total) = stop_input {
        provider_tokens(total)
    } else if let Some(occ) = stop_pct.and_then(Occupancy::percent) {
        super::AgentUsageSummary::from_reading(ContextReading::occupancy_only(
            occ,
            OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        ))
    } else if fresh_zero {
        provider_tokens(0)
    } else if !transcript_is_current || usage.compressed {
        super::AgentUsageSummary::cleared()
    } else {
        super::AgentUsageSummary::default()
    }
    .with_context_window(context_window);
    if start
        .is_some_and(|value| matches!(value.source, SessionSource::Startup | SessionSource::Clear))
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
        let parsed = match event_name {
            "SessionStart" => ParsedHook::SessionStart(parse_session_start(payload)),
            "UserPromptSubmit" => ParsedHook::UserPromptSubmit(parse_user_prompt_submit(payload)),
            "PermissionRequest" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure" => {
                ParsedHook::ToolUse(parse_tool_use(payload))
            }
            "Stop" => ParsedHook::Stop(parse_stop(payload)),
            "StopFailure" => ParsedHook::StopFailure(parse_stop_failure(payload)),
            "SubagentStart" | "SubagentStop" => ParsedHook::Subagent(parse_subagent(payload)),
            "PostCompact" => ParsedHook::PostCompact(parse_compact(payload)),
            _ => ParsedHook::Other,
        };
        let gate_tool = match &parsed {
            ParsedHook::ToolUse(tool)
                if matches!(event_name, "PermissionRequest" | "PreToolUse") =>
            {
                Some(tool)
            }
            _ => None,
        };
        let ask_kind = match event_name {
            "PermissionRequest" => Some(
                self.spec()
                    .blocking_tool_kind(gate_tool.and_then(|tool| tool.tool_name.as_deref()))
                    .unwrap_or(AskKind::Permission),
            ),
            "PreToolUse" => self
                .spec()
                .blocking_tool_kind(gate_tool.and_then(|tool| tool.tool_name.as_deref())),
            _ => None,
        };
        let mut decoded = decode_catalog_hook(QWEN_HOOKS, event_name, ask_kind);
        let session_id = optional_payload_string(payload, &["session_id"]);
        let agent_id = optional_payload_string(payload, &["agent_id"]);
        decoded.set_routing(
            HookRouting::split(
                session_id
                    .clone()
                    .or_else(|| agent_id.clone())
                    .map(Into::into),
                session_id.clone().map(Into::into),
            )
            .with_worktree(optional_payload_string(payload, &["worktree_path", "cwd"])),
        );
        let mut plan_body = None;
        let questions = match gate_tool
            .and_then(|tool| Some((tool.tool_name.as_deref()?, tool.tool_input.as_ref()?)))
        {
            Some(("exit_plan_mode", input)) => {
                let raw_plan = input.get("plan").and_then(Value::as_str);
                plan_body = raw_plan.and_then(non_empty_trimmed);
                raw_plan
                    .and_then(|plan| super::question::plan_question(plan, Vec::new()))
                    .unwrap_or_default()
            }
            Some(("ask_user_question", input)) => {
                super::question::questions(input, super::question::PreviewPolicy::None)
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        };
        let ask_detail = questions
            .first()
            .and_then(|question| question.question.lines().next().map(ToOwned::to_owned))
            .or_else(|| gate_tool.and_then(|_| super::question::permission_detail(payload)));
        decoded.set_ask(questions, ask_detail);
        decoded.set_plan_body(plan_body);
        if let ParsedHook::StopFailure(failure) = &parsed {
            let label = failure
                .last_assistant_message
                .as_deref()
                .and_then(crate::agents::context::cap_turn_error_label);
            let verdict = match failure.error {
                QwenStopError::RateLimit => Some(TurnErrorClass::PausedRateLimit),
                QwenStopError::ServerError => Some(TurnErrorClass::PausedOverloaded),
                QwenStopError::LoopDetected => Some(TurnErrorClass::Failed),
                QwenStopError::Unknown => None,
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
        let observation = lifecycle_signal(self.spec(), event_name, payload, &parsed, ask_kind)
            .and_then(|signal| {
                qwen_lifecycle(
                    signal,
                    event_name,
                    payload,
                    &parsed,
                    session_id.as_deref(),
                    agent_id.as_deref(),
                )
            });
        if let Some(observation) = observation {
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
        match selection::resolve(login_env) {
            selection::SelectionState::Found(selection) => {
                super::account::AccountProbe::Found(selection.account())
            }
            selection::SelectionState::LoggedOut => super::account::AccountProbe::LoggedOut,
            selection::SelectionState::Unavailable => super::account::AccountProbe::Unavailable(
                super::account::AccountProbeError::SourceUnavailable,
            ),
        }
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

fn has_pending_work(tasks: &[BackgroundTask], crons: &[payloads::QwenCron]) -> bool {
    tasks.iter().any(BackgroundTask::is_pending)
        || crons.iter().any(|cron| {
            cron.status
                .as_deref()
                .is_none_or(|status| !matches!(status, "completed" | "failed"))
        })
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
