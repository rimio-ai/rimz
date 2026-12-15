//! GitHub Copilot CLI command-hook adapter.
//!
//! Copilot's native camelCase command hooks provide lifecycle truth and its
//! synchronous permission/question gates. RimZ owns one whole hook file at
//! `$COPILOT_HOME/hooks/rimz.json`; commands guard feed failures with `|| true`.
//! Decision stdout stays empty; post-tool replies may carry deadline context.
//! A reversible managed statusline supplies live context, with
//! metadata-only OTel chat spans as the fallback when that bridge is unhealthy.

mod account;
mod account_usage;
mod install;
mod otel;
mod paths;
mod payloads;
mod settings;
mod spend;
mod statusline;
mod subagent;
mod transcript;

use crate::agents::capabilities::*;
use crate::agents::context::reading::{ChannelReadingShape, ContextReadingShape, OccupancyMeasure};
use crate::agents::payload::decode_or_default;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, ConcernCoverage, CoverageAnnotations,
    DecoderObservations, HookContextReply, HookCoverage, HookInstallSupport, LifecycleAnnotations,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, ThreadKey, ToolClassification,
    TurnLifecycleReadiness, UserCoverage,
};
use super::hook_types::{HookEventSpec, decode_catalog_hook};
use super::lifecycle::{LifecycleSignal, ToolEffect};
use super::managed_source::ManagedSource;
use super::managed_statusline::{ManagedStatusLineSpec, RenderingOptions, WrapPolicy};
use super::observation::payload_has_context_observation;
use super::{
    AgentLifecycleObservation, AgentTurnError, AgentUsageSummary, AskKind, HookOutput, HookRouting,
    LocalContextRefresh, LocalContextRefreshCtx, RefreshTrigger, Result, SanitizedPrompt,
    SessionOrigin, SpawnedSubagent, SubagentCorrelation, SubagentCorrelationInput,
    SubagentIdentity, SubagentSpawnInput, TranscriptMessage, optional_payload_string,
    resolve_subagent_identity, sanitize_user_prompt,
};
#[cfg(test)]
use crate::agents::PermissionMode;
use crate::ids::AgentSessionId;
use crate::transcript::AskQuestion;

static COPILOT_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "copilot",
    aliases: &[],
    display_name: "Copilot",
    brand: Brand {
        emblem: None,
        color: 99,
        color_rgb: (0x85, 0x34, 0xf3),
    },
    plan_label: PlanLabel::Prefixed { prefix: "Copilot" },
    plan_capacities: None,
    sub_providers: &[],
    expected_windows: &[],
    tools: ToolClassification {
        input_key: None,
        mutating: &["bash", "powershell", "create", "edit"],
        editing: &["create", "edit"],
        blocking: &[("ask_user", AskKind::Question)],
    },
    capabilities: Capabilities {
        turn_lifecycle: TurnLifecycleReadiness::Ready,
        native_signals: NativeLifecycleSignals {
            turn_started: true,
            turn_ended: true,
            tool_used: true,
            awaiting_input: true,
            compaction_ended: false,
        },
        observes_compaction: true,
        reads_live_context: true,
        context_reading: ContextReadingShape::PerChannel {
            push: ChannelReadingShape::ProviderAndCall {
                occupancy_only_measure: OccupancyMeasure::ProviderFigure,
            },
            hook_observed: ChannelReadingShape::ProviderAndCall {
                occupancy_only_measure: OccupancyMeasure::ProviderFigure,
            },
            mod_report: ChannelReadingShape::None,
            local: ChannelReadingShape::Call,
            lifecycle: ChannelReadingShape::None,
        },
        hook_install: HookInstallSupport::Managed,
        authoritative_account_spend: false,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Replace,
        account_login_surface: true,
        hook_context: Some(HookContextReply::TopLevel {
            event: "postToolUse",
            key: "additionalContext",
        }),
        prompt_context: false,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: true,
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
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: false,
            permission_tool: true,
            plan_body: false,
            plan_approval_ask: false,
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
    coverage: COPILOT_COVERAGE,
    user_coverage: COPILOT_USER_COVERAGE,
    lifecycle_hooks: COPILOT_LIFECYCLE_HOOKS,
    default_context_window: None,
    default_model: None,
    process_names: &["copilot", "node"],
    bin_names: &["copilot"],
    bin_identity: None,
    extra_bin_dirs: &[],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        picker: Some(&["copilot", "--resume"]),
        definitions: crate::agents::definition::DefinitionSpec::EMPTY,
        program: Some("copilot"),
        fixed_args: &[],
        prompt: super::PromptStyle::Flag("--interactive"),
        resume: Some(super::SessionCommand {
            before_id: &["copilot", "--resume"],
            after_id: &[],
        }),
        fork: None,
        permission: super::LaunchPermissionArgs {
            ask: &["--mode", "interactive"],
            auto: &["--autopilot"],
            yolo: &["--allow-all"],
            plan: &["--plan"],
            auto_approve: super::AutoApproveSupport::RunsAsYolo,
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Unsupported,
            auto_compact: None,
            model: Some(super::StaticPresetMatcher::Flag(&["--model"])),
            effort: Some(super::StaticPresetMatcher::Flag(&[
                "--reasoning-effort",
                "--effort",
            ])),
            system_prompt_file: None,
            fast: super::FastSwitch::NONE,
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: None,
        compact: Some(super::CompactRecipe {
            token: "/compact",
            guidance: super::CompactGuidance::Bare,
            continuation: super::CompactContinuation::SeparatePrompt,
            mid_turn: super::CompactMidTurn::InterruptThenCommand,
        }),
    },
};

const COPILOT_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "sessionStart/userPromptSubmitted/agentStop",
    },
    permission: ConcernCoverage::Wired {
        via: "permissionRequest",
    },
    plan_approval: ConcernCoverage::Unsupported {
        reason: "plan mode has no approval hook",
    },
    user_question: ConcernCoverage::Wired {
        via: "preToolUse(ask_user) + notification(elicitation_dialog)",
    },
    answer: ConcernCoverage::Unsupported {
        reason: "no native answer protocol; answer in the pane",
    },
    compaction: ConcernCoverage::Partial {
        via: "preCompact + next lifecycle signal",
        gap: "no native post-compact hook",
    },
    subagents: ConcernCoverage::Partial {
        via: "child hooks joined to parent subagent.started agentId and subagent.completed",
        gap: "child permission requests arrive on the parent session",
    },
    launch_reminders: ConcernCoverage::Unsupported {
        reason: "no additive system-text launch channel is implemented",
    },
    background_parking: ConcernCoverage::Unsupported {
        reason: "no parked-on-background signal",
    },
    background_shells: ConcernCoverage::Unsupported {
        reason: "background shells are not mapped",
    },
    session_end: ConcernCoverage::Wired { via: "sessionEnd" },
    idle_notification: ConcernCoverage::Partial {
        via: "agentStop + stall window",
        gap: "notification(agent_idle) covers background agents only",
    },
    context_usage: ConcernCoverage::Wired {
        via: "statusline window/fill/occupied/current and cumulative token scopes",
    },
    realtime_cost: ConcernCoverage::Partial {
        via: "statusline ai_used credits, else token scopes priced by the local book",
        gap: "without credits, totals are estimated at the currently-resolved model",
    },
    rich_context: ConcernCoverage::Wired {
        via: "command statusline payload with metadata-only OTel fallback",
    },
    hook_install: ConcernCoverage::Wired {
        via: "$COPILOT_HOME/hooks/rimz.json + reversible settings.json statusline",
    },
    account_spend: ConcernCoverage::Partial {
        via: "finalized session.shutdown credits, else tokens priced by the local book",
        gap: "no authoritative account dollar ledger",
    },
    tool_stats: ConcernCoverage::Unsupported {
        reason: "tool statistics are not integrated for this adapter",
    },
    remote_control: ConcernCoverage::Unsupported {
        reason: "remote-control preflight is not wired",
    },
};

const COPILOT_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "the card tracks every turn from session start to session end",
    },
    live: CapabilityLevel::Partial {
        shows: "context fill, current-call composition, session tokens, and a dollar figure",
        limit: "without metered AI credits, dollars are estimated at the resolved model",
    },
    history: CapabilityLevel::Partial {
        shows: "per-session tokens and dollars in rimz stats",
        limit: "dollars come from session credits rather than an account billing ledger",
    },
    account: CapabilityLevel::Partial {
        shows: "plan plus named monthly credit and chat windows",
        limit: "no 5h or 7d windows, and account dollars stay unavailable",
    },
    ask: CapabilityLevel::Full {
        note: "permission requests and agent questions reach rimz asks with their options",
    },
    subagents: CapabilityLevel::Partial {
        shows: "children appear with their model, track tools, and finish with exact tokens",
        limit: "a child's permission request waits on the parent card instead",
    },
};

const COPILOT_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
    registered: HookCoverage::Native {
        event: "sessionStart",
    },
    turn_started: HookCoverage::Native {
        event: "userPromptSubmitted",
    },
    turn_ended: HookCoverage::Native { event: "agentStop" },
    tool_used: HookCoverage::Native {
        event: "postToolUse",
    },
    awaiting_input: HookCoverage::Native {
        event: "permissionRequest",
    },
    subagent_started: HookCoverage::Derived {
        via: "child userPromptSubmitted joined to parent subagent.started agentId",
        gap: "child permission requests arrive on the parent session",
    },
    subagent_stopped: HookCoverage::Derived {
        via: "child agentStop plus parent subagent.completed token reconciliation",
        gap: "child permission requests arrive on the parent session",
    },
    compacting: HookCoverage::Native {
        event: "preCompact",
    },
    compaction_ended: HookCoverage::Derived {
        via: "next lifecycle signal + display-window expiry",
        gap: "no native post-compact hook",
    },
    ended: HookCoverage::Native {
        event: "sessionEnd",
    },
    lost: HookCoverage::Derived {
        via: "rimz exec wrapper",
        gap: "native hooks do not report mux-session death",
    },
};

const COPILOT_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle(
        "sessionStart",
        r#"{"sessionId":"sess-1","source":"startup"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "userPromptSubmitted",
        r#"{"sessionId":"sess-1","prompt":"fix auth"}"#,
    )
    .progress(),
    HookEventSpec::blocking(
        "preToolUse",
        r#"{"sessionId":"sess-1","toolName":"ask_user","toolArgs":{"question":"Proceed?"}}"#,
        AskKind::Question,
    )
    .synchronous()
    .with_matcher("ask_user")
    .with_lifecycle_fallback(),
    HookEventSpec::blocking(
        "notification",
        r#"{"session_id":"sess-1","notification_type":"elicitation_dialog","message":"Please answer"}"#,
        AskKind::Question,
    )
    .with_lifecycle_fallback(),
    HookEventSpec::lifecycle("postToolUse", r#"{"sessionId":"sess-1","toolName":"edit"}"#)
        .progress(),
    HookEventSpec::lifecycle(
        "postToolUseFailure",
        r#"{"sessionId":"sess-1","toolName":"bash","error":"failed"}"#,
    )
    .progress(),
    HookEventSpec::blocking(
        "permissionRequest",
        r#"{"sessionId":"sess-1","toolName":"bash"}"#,
        AskKind::Permission,
    )
    .synchronous(),
    HookEventSpec::lifecycle(
        "agentStop",
        r#"{"sessionId":"sess-1","stopReason":"end_turn"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("preCompact", r#"{"sessionId":"sess-1","trigger":"auto"}"#),
    HookEventSpec::lifecycle(
        "errorOccurred",
        r#"{"sessionId":"sess-1","recoverable":true,"error":{"message":"retry"}}"#,
    ),
    HookEventSpec::lifecycle(
        "sessionEnd",
        r#"{"sessionId":"sess-1","reason":"user_exit"}"#,
    )
    .session_ended(),
];

// If Copilot starts rejecting unknown top-level keys, move the ownership
// marker into the first hook entry's `env` overlay after live verification.
const HOOK_SOURCE: &str = include_str!("hooks.json");

const COPILOT_MANAGED_SOURCE: ManagedSource = ManagedSource::new(
    "copilot",
    HOOK_SOURCE,
    COPILOT_HOOKS,
    "hook file",
    paths::hooks_path,
);

const STATUS_LINE_COMMAND: &str = "RIMZ_AGENT_PID=$PPID exec rimz statusline feed --source copilot";
const RIMZ_STATUS_LINE_MARKER: &str = "rimz statusline feed --source copilot";
const STATUS_LINE: ManagedStatusLineSpec = ManagedStatusLineSpec {
    key_path: &["statusLine"],
    command: STATUS_LINE_COMMAND,
    command_marker: RIMZ_STATUS_LINE_MARKER,
    rendering_options: RenderingOptions::Only(&["padding", "refreshInterval"]),
    wrap_policy: WrapPolicy::CommandMode,
    required_for_install: true,
};

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct CopilotAdapter;

impl crate::agents::capabilities::CoreCapability for CopilotAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &COPILOT_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        use super::{AgentHookClass, ClassificationSample};

        let mut samples = super::hook_types::catalog_classification_corpus(COPILOT_HOOKS);
        samples.push(ClassificationSample::new(
            "preToolUse",
            json!({"sessionId":"sess-1","toolName":"bash"}),
            AgentHookClass::Lifecycle,
            None,
        ));
        for notification in ["agent_idle", "agent_completed"] {
            samples.push(ClassificationSample::new(
                "notification",
                json!({"session_id":"sess-1","notification_type":notification}),
                AgentHookClass::Lifecycle,
                None,
            ));
        }
        super::AdapterConformance {
            classification: samples,
            context_cost: Some(super::ContextCostFixture {
                payload: serde_json::from_str(include_str!(
                    "tests/fixtures/statusline-modern.json"
                ))
                .expect("valid Copilot statusline fixture"),
            }),
            context_model: vec![super::ContextModelFixture {
                effort: "medium",
                producer: super::ContextModelProducer::Push {
                    source: "copilot",
                    payload: serde_json::from_str(include_str!(
                        "tests/fixtures/statusline-modern.json"
                    ))
                    .expect("valid Copilot statusline fixture"),
                },
            }],
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::HookCapability for CopilotAdapter {
    fn hook_env_keys(&self) -> &'static [&'static str] {
        &["COPILOT_OTEL_FILE_EXPORTER_PATH"]
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let parsed: payloads::CopilotHookPayload = decode_or_default(payload);
        let tools = parsed.normalized_tool_calls();
        let tool = tools.selected();
        let ask_kind = if event_name == "permissionRequest" {
            Some(AskKind::Permission)
        } else if event_name == "preToolUse" {
            self.spec()
                .blocking_tool_kind(tool.and_then(|tool| tool.name))
        } else if event_name == "notification"
            && parsed.notification_type == payloads::CopilotNotificationType::ElicitationDialog
        {
            Some(AskKind::Question)
        } else {
            None
        };
        let mut decoded = decode_catalog_hook(COPILOT_HOOKS, event_name, ask_kind);
        decoded.set_routing(
            HookRouting::session(parsed.session_id.clone().map(Into::into))
                .with_worktree(optional_payload_string(payload, &["worktree_path", "cwd"])),
        );
        let questions = if event_name == "preToolUse" {
            tool.filter(|tool| tool.name == Some("ask_user"))
                .and_then(|tool| tool.args?.as_object())
                .and_then(|args| {
                    let question = ["question", "prompt", "message"]
                        .into_iter()
                        .find_map(|key| args.get(key).and_then(Value::as_str))
                        .or_else(|| args.values().find_map(Value::as_str))?
                        .trim();
                    (!question.is_empty()).then(|| {
                        vec![AskQuestion {
                            question: question.to_owned(),
                            options: Vec::new(),
                            multi_select: false,
                            has_option_previews: false,
                        }]
                    })
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let ask_detail = if event_name == "permissionRequest" {
            tool.and_then(|tool| tool.name)
                .map(str::to_owned)
                .filter(|name| !name.is_empty())
        } else if event_name == "notification" && ask_kind.is_some() {
            parsed.message.clone()
        } else {
            questions.first().map(|question| question.question.clone())
        };
        decoded.set_ask(questions, ask_detail);
        decoded.set_turn_error(
            (event_name == "errorOccurred")
                .then(|| {
                    (parsed.recoverable == Some(false)).then_some(())?;
                    let label = parsed
                        .error
                        .clone()
                        .and_then(payloads::CopilotHookError::into_message)
                        .map(|message| message.trim().chars().take(500).collect::<String>())
                        .filter(|message| !message.is_empty())?;
                    let at = parsed
                        .timestamp
                        .as_ref()
                        .and_then(Value::as_i64)
                        .and_then(|millis| Timestamp::from_millisecond(millis).ok())
                        .unwrap_or_else(Timestamp::now);
                    Some(AgentTurnError::classified(at, Some(label), None))
                })
                .flatten(),
        );
        if payload_has_context_observation(payload) {
            decoded.set_observed_context(self.observe_context(self.spec().kind, payload));
        }
        let awaiting = |kind, detail, native_key, permission_tool| LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind,
            ask_id: None,
            detail,
            native_key,
            granted_mode: None,
            permission_tool,
            plan_excerpt: None,
        };
        let signal = match (event_name, ask_kind) {
            ("sessionStart", _)
                if parsed
                    .initial_prompt
                    .as_deref()
                    .is_some_and(|prompt| !prompt.trim().is_empty()) =>
            {
                LifecycleSignal::TurnStarted { turn_id: None }
            }
            ("sessionStart", _) => LifecycleSignal::Registered,
            ("userPromptSubmitted", _) => LifecycleSignal::TurnStarted { turn_id: None },
            ("notification", Some(kind)) => awaiting(kind, parsed.message.clone(), None, None),
            ("permissionRequest", Some(kind)) => awaiting(
                kind,
                None,
                tools.command_key(),
                (kind == AskKind::Permission)
                    .then(|| {
                        tool.and_then(|tool| {
                            crate::agent_activity::ToolUse::from_parts(
                                tool.name,
                                tool.args,
                                payload.get("cwd").and_then(Value::as_str),
                            )
                        })
                    })
                    .flatten(),
            ),
            ("preToolUse", Some(kind)) => awaiting(kind, None, None, None),
            ("preToolUse", None) => LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                native_key: None,
                turn_id: None,
            },
            ("postToolUse" | "postToolUseFailure", _) => LifecycleSignal::ToolUsed {
                effect: tools.strongest_effect(&self.spec().tools),
                name: None,
                native_key: tools.command_key(),
                turn_id: None,
            },
            ("agentStop", _) => LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            ("preCompact", _) => LifecycleSignal::Compacting,
            ("sessionEnd", _) => LifecycleSignal::Ended,
            _ => return Ok(decoded),
        };
        let mut observation = AgentLifecycleObservation::new(
            parsed.session_id.clone().map(AgentSessionId::from),
            signal,
        )
        .with_worktree_from_payload(payload);
        if let Some(session_id) = parsed.session_id.as_deref() {
            observation.transcript_path = parsed
                .transcript_path
                .as_deref()
                .and_then(|path| paths::validated_transcript_path(Path::new(path), session_id))
                .or_else(|| {
                    paths::session_transcript_path(session_id, login_env)
                        .filter(|path| path.is_file())
                })
                .map(|path| path.to_string_lossy().into_owned());
        }
        if event_name == "sessionStart"
            && matches!(parsed.source.as_deref(), Some("startup" | "new"))
        {
            observation.origin = Some(SessionOrigin::Fresh);
        }
        if event_name == "userPromptSubmitted" {
            observation.task = sanitize_user_prompt(parsed.prompt.as_deref());
            observation.prompt = SanitizedPrompt::new(parsed.prompt.as_deref());
        }
        decoded.set_final_message(
            (event_name == "agentStop")
                .then_some(observation.transcript_path.as_deref())
                .flatten()
                .and_then(|path| transcript::last_assistant_message(Path::new(path))),
        );
        decoded.attach_lifecycle(observation);
        Ok(decoded)
    }

    fn correlate_subagent(
        &self,
        input: SubagentCorrelationInput<'_>,
    ) -> Option<SubagentCorrelation> {
        let (child_id, parent_id) = match resolve_subagent_identity(
            self.spec().kind,
            "transcript_correlation",
            Some(input.child_agent_id.as_str()),
            Some(input.parent_agent_id.as_str()),
            &Value::Null,
        ) {
            SubagentIdentity::Resolved {
                agent_id,
                parent_agent_id,
            } => (agent_id, parent_agent_id),
            SubagentIdentity::Quarantined => return None,
        };
        let parent_transcript = input
            .parent_transcript_path
            .map(Path::to_path_buf)
            .or_else(|| paths::session_transcript_path(parent_id.as_str(), input.login_env))?;
        let correlated =
            subagent::correlate(&parent_transcript, parent_id.as_str(), child_id.as_str())?;
        Some(SubagentCorrelation {
            agent_name: correlated.agent_name,
            role: None,
            task: correlated.task,
            prompt: sanitize_user_prompt(correlated.prompt.as_deref()),
            model: correlated.model,
        })
    }

    fn spawned_subagents(&self, input: SubagentSpawnInput<'_>) -> Vec<SpawnedSubagent> {
        let Some(parent_transcript) =
            input
                .parent_transcript_path
                .map(Path::to_path_buf)
                .or_else(|| {
                    paths::session_transcript_path(input.parent_agent_id.as_str(), input.login_env)
                })
        else {
            return Vec::new();
        };
        subagent::completed(&parent_transcript, input.parent_agent_id.as_str())
            .into_iter()
            .map(|child| SpawnedSubagent {
                child_agent_id: AgentSessionId::from(child.child_id),
                agent_name: child.agent_name,
                role: child.task.clone(),
                prompt: sanitize_user_prompt(child.prompt.as_deref()),
                model: child.model,
                usage: AgentUsageSummary::default().with_run_total_tokens(child.total_tokens),
                finished: true,
                interrupted: false,
            })
            .collect()
    }
}

impl crate::agents::capabilities::InstallationCapability for CopilotAdapter {
    fn hooks_disabled(
        &self,
        cwd: &Path,
        login_env: &BTreeMap<String, String>,
    ) -> Option<crate::agents::SettingsConflict> {
        settings::hooks_disabled(cwd, login_env)
    }

    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&install::MANAGED_INTEGRATION)
    }
}

impl crate::agents::capabilities::LaunchCapability for CopilotAdapter {
    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn ask_unenforced(
        &self,
        cwd: &Path,
        login_env: &BTreeMap<String, String>,
    ) -> Option<crate::agents::SettingsConflict> {
        settings::ask_unenforced(cwd, login_env)
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["COPILOT_HOME"]
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        paths::copilot_home_from(
            env.get("COPILOT_HOME").map(std::ffi::OsStr::new),
            env.get("HOME").map(std::ffi::OsStr::new),
        )
    }

    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::Frontmatter
    }

    fn parse_version(&self, stdout: &str, stderr: &str) -> Option<String> {
        parse_copilot_version(stdout).or_else(|| parse_copilot_version(stderr))
    }

    fn launch_env(&self) -> Vec<(&'static str, &'static str)> {
        vec![(
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT",
            "false",
        )]
    }

    fn room_env(&self, runtime: &crate::disk::paths::RuntimePaths) -> BTreeMap<String, String> {
        room_env_from(
            runtime,
            crate::utils::env::var_os("COPILOT_OTEL_FILE_EXPORTER_PATH").as_deref(),
            crate::utils::env::var_os("OTEL_EXPORTER_OTLP_ENDPOINT").as_deref(),
            crate::utils::env::var_os("COPILOT_OTEL_EXPORTER_TYPE").as_deref(),
            crate::utils::env::var_os("OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT")
                .as_deref(),
        )
    }
}

impl crate::agents::capabilities::TranscriptCapability for CopilotAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        transcript::parse_messages(lines)
    }
}

impl crate::agents::capabilities::ContextCapability for CopilotAdapter {
    fn observe_context(&self, source: &str, payload: &Value) -> Option<super::ContextObservation> {
        let parsed = statusline::StatuslinePayload::parse(payload)?;
        let agent_id = parsed.session_id.clone()?;
        super::ContextObservation::new(agent_id, parsed.into_context(source, Timestamp::now())?)
    }

    fn context_cost(
        &self,
        payload: &Value,
        prices: &dyn Fn() -> std::sync::Arc<super::PriceBook>,
    ) -> Option<super::AgentCost> {
        statusline::StatuslinePayload::parse(payload)?.cost(prices)
    }

    fn local_context_refresh(
        &self,
        trigger: RefreshTrigger<'_>,
        ctx: &LocalContextRefreshCtx<'_>,
    ) -> Option<LocalContextRefresh> {
        let statusline_installed = paths::settings_path_from(
            ctx.login_env
                .get("RIMZ_COPILOT_SETTINGS")
                .map(std::ffi::OsStr::new),
            ctx.login_env.get("COPILOT_HOME").map(std::ffi::OsStr::new),
            ctx.login_env.get("HOME").map(std::ffi::OsStr::new),
        )
        .is_ok_and(|path| install::statusline_installed(&path));
        local_context_refresh_with_statusline(statusline_installed, trigger, ctx)
    }
}

impl crate::agents::capabilities::AccountCapability for CopilotAdapter {
    fn probe_account(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> crate::agents::account::AccountProbe {
        account::probe()
    }

    fn probe_account_usage(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> crate::agents::AccountUsageProbe {
        account_usage::probe_usage()
    }
}

impl crate::agents::capabilities::SpendingCapability for CopilotAdapter {
    fn session_transcript(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        if let Some(path) = prior_path
            .and_then(|path| paths::validated_transcript_path(path, session_id))
            .filter(|path| path.is_file())
        {
            return Some(path);
        }
        paths::session_transcript_path(session_id, login_env)
    }

    fn spending_sources(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        paths::copilot_home()
            .map(|home| {
                crate::agents::spending::SpendingSource::tree(
                    home.join("session-state"),
                    "*/events.jsonl",
                )
            })
            .unwrap_or_default()
    }

    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&crate::agents::spending::SpendCursor>,
        prices: &super::PriceBook,
    ) -> crate::agents::spending::SpendParse {
        spend::parse(path, resume, prices)
    }
}

fn parse_copilot_version(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let token = line
            .trim()
            .strip_prefix("GitHub Copilot CLI ")?
            .strip_suffix('.')?;
        token
            .parse::<super::version::CliVersion>()
            .ok()
            .map(|version| version.to_string())
    })
}

fn local_context_refresh_with_statusline(
    statusline_installed: bool,
    trigger: RefreshTrigger<'_>,
    ctx: &LocalContextRefreshCtx<'_>,
) -> Option<LocalContextRefresh> {
    if statusline_installed {
        return None;
    }
    if let RefreshTrigger::Hook(event_name) = trigger
        && !matches!(
            event_name,
            "sessionStart"
                | "userPromptSubmitted"
                | "postToolUse"
                | "postToolUseFailure"
                | "agentStop"
        )
    {
        return None;
    }
    otel::refresh(ctx)
}

fn room_env_from(
    runtime: &crate::disk::paths::RuntimePaths,
    explicit_file: Option<&OsStr>,
    otlp_endpoint: Option<&OsStr>,
    exporter_type: Option<&OsStr>,
    capture_content: Option<&OsStr>,
) -> BTreeMap<String, String> {
    let mut ambient = BTreeMap::new();
    for (key, value) in [
        ("COPILOT_OTEL_FILE_EXPORTER_PATH", explicit_file),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", otlp_endpoint),
        ("COPILOT_OTEL_EXPORTER_TYPE", exporter_type),
        (
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT",
            capture_content,
        ),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            ambient.insert(key.to_owned(), value.to_string_lossy().into_owned());
        }
    }
    if ambient.contains_key("COPILOT_OTEL_FILE_EXPORTER_PATH") {
        return ambient;
    }

    if paths::otlp_only_config(otlp_endpoint, exporter_type) {
        tracing::warn!(
            "Copilot direct-launch enrichment is unavailable because an OTLP exporter is configured; set COPILOT_OTEL_FILE_EXPORTER_PATH to retain a file source"
        );
        return ambient;
    }

    BTreeMap::from([
        (
            "COPILOT_OTEL_FILE_EXPORTER_PATH".to_owned(),
            runtime.copilot_otel_path().to_string_lossy().into_owned(),
        ),
        (
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT".to_owned(),
            "false".to_owned(),
        ),
    ])
}

// Capabilities this agent has no behavior for; every method keeps its
// default from `agents::capabilities`.
impl crate::agents::capabilities::RuntimeControlCapability for CopilotAdapter {}
impl crate::agents::capabilities::SessionCapability for CopilotAdapter {}

#[cfg(test)]
mod tests;
