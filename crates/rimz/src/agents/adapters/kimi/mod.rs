//! Kimi Code command-hook and durable agent-record adapter.

mod account;
mod install;
mod oauth_usage;
mod payloads;
mod spend;
mod subagents;
mod transcript;
mod wire;

use crate::agents::capabilities::*;
use crate::agents::payload::decode_or_default;
use std::collections::BTreeMap;

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;
use tracing::debug;

use super::context::AgentTokenUsage;
use super::context::reading::{
    ChannelReadingShape, ContextReading, ContextReadingShape, Occupancy, OccupancyMeasure,
};
use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, ConcernCoverage, CoverageAnnotations,
    DecoderObservations, HookCoverage, HookInstallSupport, LifecycleAnnotations,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, ThreadKey, ToolClassification,
    TurnLifecycleReadiness, UserCoverage,
};
use super::hook_types::{HookEventSpec, decode_catalog_hook};
use super::lifecycle::{LifecycleSignal, ToolEffect};
use super::{
    AgentLifecycleObservation, AgentTurnError, FieldPatch, HookOutput, HookRouting,
    LocalContextPatch, LocalContextRefresh, LocalContextRefreshCtx, LocalTokenPatch,
    RefreshTrigger, Result, SanitizedPrompt, TranscriptStat, non_empty_trimmed,
    sanitize_user_prompt,
};
#[cfg(test)]
use crate::agents::PermissionMode;
use crate::ids::AgentSessionId;
use crate::transcript::AskQuestion;

const KIMI_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle( "SessionStart", r#"{"session_id":"s"}"#).progress(),
    HookEventSpec::lifecycle( "UserPromptSubmit", r#"{"session_id":"s","prompt":[{"type":"text","text":"fix"}]}"#).progress(),
    HookEventSpec::lifecycle( "TurnStarted", r#"{"session_id":"s","origin_kind":"task"}"#).progress(),
    HookEventSpec::blocking( "PreToolUse", r#"{"session_id":"s","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Continue?"}]}}"#, super::AskKind::Question)
        .with_matcher(".*")
        .synchronous()
        .with_lifecycle_fallback(),
    HookEventSpec::lifecycle( "PostToolUse", r#"{"session_id":"s","tool_name":"Write"}"#)
        .with_matcher(".*")
        .progress(),
    HookEventSpec::lifecycle( "PostToolUseFailure", r#"{"session_id":"s","tool_name":"Bash"}"#)
        .with_matcher(".*")
        .progress(),
    HookEventSpec::blocking( "PermissionRequest", r#"{"session_id":"s","tool_call_id":"r","tool_name":"Bash","action":"Run shell"}"#, super::AskKind::Permission)
        .with_matcher(".*")
        .synchronous()
        .with_lifecycle_fallback(),
    HookEventSpec::lifecycle( "PermissionResult", r#"{"session_id":"s","tool_call_id":"r","tool_name":"Bash","decision":"approved"}"#)
        .with_matcher(".*")
        .progress(),
    HookEventSpec::lifecycle( "Stop", r#"{"session_id":"s"}"#).progress(),
    HookEventSpec::lifecycle( "StopFailure", r#"{"session_id":"s","error_type":"RuntimeError"}"#),
    HookEventSpec::lifecycle( "Interrupt", r#"{"session_id":"s","turn_id":"t","reason":"cancelled"}"#).progress(),
    HookEventSpec::lifecycle( "SessionEnd", r#"{"session_id":"s"}"#).session_ended(),
    HookEventSpec::lifecycle( "PreCompact", r#"{"session_id":"s","trigger":"manual"}"#),
    HookEventSpec::lifecycle( "PostCompact", r#"{"session_id":"s","trigger":"auto"}"#),
    HookEventSpec::lifecycle( "Notification", r#"{"session_id":"s","notification_type":"task.completed"}"#).progress(),
];

static KIMI_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "kimi",
    aliases: &[],
    display_name: "Kimi",
    brand: Brand {
        emblem: None,
        color: 33,
        color_rgb: (0x00, 0x7c, 0xff),
    },
    plan_label: PlanLabel::Prefixed { prefix: "Kimi" },
    plan_capacities: None,
    expected_windows: &["5h", "7d"],
    tools: ToolClassification {
        input_key: None,
        mutating: &["Bash", "Write", "Edit"],
        editing: &["Write", "Edit"],
        blocking: &[
            ("AskUserQuestion", super::AskKind::Question),
            ("ExitPlanMode", super::AskKind::PlanApproval),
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
        context_reading: ContextReadingShape::Uniform(ChannelReadingShape::Call),
        hook_install: HookInstallSupport::Managed,
        authoritative_account_spend: false,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Supplement,
        account_login_surface: true,
        hook_context: None,
        prompt_context: false,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: true,
        context_lags_compaction: false,
        lifecycle_reports_fill: false,
        registers_lazily: false,
        reports_start_on_resume: true,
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
        allows_scenario_set_model: false,
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: true,
            permission_tool: true,
            plan_body: false,
            plan_approval_ask: true,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: false,
            session_end_reason: false,
            request_retry: false,
            native_child_lifecycle: true,
            native_child_outcome: true,
            native_child_cost: false,
            background_shells: false,
            background_scripts: false,
        },
    },
    coverage: KIMI_COVERAGE,
    user_coverage: KIMI_USER_COVERAGE,
    lifecycle_hooks: KIMI_LIFECYCLE_HOOKS,
    default_context_window: Some(262_144),
    default_model: None,
    process_names: &["kimi", "kimi-code"],
    bin_names: &["kimi"],
    bin_identity: None,
    extra_bin_dirs: &[".kimi-code/bin"],
    thread_key: ThreadKey::SessionDir,
    launch: super::LaunchSpec {
        picker: Some(&["kimi", "--session"]),
        definitions: crate::agents::definition::DefinitionSpec {
            home_series: Some("Kimi"),
            ..crate::agents::definition::DefinitionSpec::EMPTY
        },
        program: Some("kimi"),
        fixed_args: &[],
        prompt: super::PromptStyle::None,
        resume: Some(super::SessionCommand {
            before_id: &["kimi", "--session"],
            after_id: &[],
        }),
        fork: None,
        permission: super::LaunchPermissionArgs {
            ask: &[],
            auto: &["--auto"],
            yolo: &["--yolo"],
            plan: &["--plan"],
            auto_approve: super::AutoApproveSupport::RunsAsYolo,
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Unsupported,
            model: Some(super::StaticPresetMatcher::Flag(&["--model", "-m"])),
            fast: super::FastSwitch::Unsupported {
                fix: "use --model kimi-for-coding-highspeed",
                off_fix: None,
            },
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

const KIMI_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "SessionStart/UserPromptSubmit/TurnStarted/Stop",
    },
    permission: ConcernCoverage::Wired {
        via: "PermissionRequest hook",
    },
    plan_approval: ConcernCoverage::Wired {
        via: "PermissionRequest ExitPlanMode",
    },
    user_question: ConcernCoverage::Wired {
        via: "PreToolUse AskUserQuestion",
    },
    answer: ConcernCoverage::Unsupported {
        reason: "native Kimi UI owns answers",
    },
    compaction: ConcernCoverage::Wired {
        via: "PreCompact/PostCompact",
    },
    subagents: ConcernCoverage::Partial {
        via: "durable subagent records at root hooks",
        gap: "starts arrive at the next root hook; resumed children stay closed",
    },
    launch_reminders: ConcernCoverage::Unsupported {
        reason: "no additive system-text launch channel is implemented",
    },
    background_parking: ConcernCoverage::Unsupported {
        reason: "background parking is not mapped",
    },
    background_shells: ConcernCoverage::Unsupported {
        reason: "background shells are not mapped",
    },
    session_end: ConcernCoverage::Wired { via: "SessionEnd" },
    idle_notification: ConcernCoverage::Partial {
        via: "turn boundaries + ask path + stall window",
        gap: "no idle notification hook",
    },
    context_usage: ConcernCoverage::Partial {
        via: "derived from Wire usage.record token totals",
        gap: "kimi-code omits the exact context ratio from the durable log",
    },
    realtime_cost: ConcernCoverage::Wired {
        via: "priced Wire usage.record (model present)",
    },
    rich_context: ConcernCoverage::Unsupported {
        reason: "no push transport; bounded Wire tail only",
    },
    hook_install: ConcernCoverage::Wired {
        via: "~/.kimi-code/config.toml [[hooks]]",
    },
    account_spend: ConcernCoverage::Partial {
        via: "managed OAuth quota plus priced agent-record tokens",
        gap: "effective provider attribution and non-USD balance currency need shared model support",
    },
    tool_stats: ConcernCoverage::Unsupported {
        reason: "tool statistics are not integrated for this adapter",
    },
    remote_control: ConcernCoverage::Unsupported {
        reason: "no remote-control surface",
    },
};

const KIMI_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "the card tracks the session from start through every turn to close",
    },
    live: CapabilityLevel::Partial {
        shows: "token totals and live session dollars, including every child's spend",
        limit: "kimi-code omits the exact context ratio, so the fill gauge is derived",
    },
    history: CapabilityLevel::Partial {
        shows: "past sessions read end to end, with per-turn tokens and dollars",
        limit: "provider attribution and non-USD balances stay unresolved",
    },
    account: CapabilityLevel::Full {
        note: "managed OAuth identity, plan, and every quota window with fill and reset",
    },
    ask: CapabilityLevel::Full {
        note: "permission prompts, plan approvals, and questions all reach rimz asks",
    },
    subagents: CapabilityLevel::Partial {
        shows: "children nest under the parent card with their own lifecycle",
        limit: "children appear at the next hook; finished children stay closed on resume",
    },
};

const KIMI_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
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
    subagent_started: HookCoverage::Derived {
        via: "durable subagent.spawned records",
        gap: "next root hook opens new children; resumed children stay closed",
    },
    subagent_stopped: HookCoverage::Derived {
        via: "durable subagent terminal records",
        gap: "next root hook closes children; cancelled children show as finished",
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

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct KimiAdapter;

fn kimi_ask_kind(
    adapter: &KimiAdapter,
    event_name: &str,
    parsed: &payloads::KimiHookPayload,
) -> Option<super::AskKind> {
    match event_name {
        "PermissionRequest" => Some(
            adapter
                .spec()
                .blocking_tool_kind(parsed.tool_name.as_deref())
                .unwrap_or(super::AskKind::Permission),
        ),
        "PreToolUse"
            if parsed.tool_name.as_deref() == Some("AskUserQuestion")
                && !parsed.question_background() =>
        {
            Some(super::AskKind::Question)
        }
        _ => None,
    }
}

fn kimi_questions(event_name: &str, parsed: &payloads::KimiHookPayload) -> Vec<AskQuestion> {
    (event_name == "PreToolUse" && parsed.tool_name.as_deref() == Some("AskUserQuestion"))
        .then(|| parsed.tool_input.as_ref().and_then(parse_questions))
        .flatten()
        .unwrap_or_default()
}

fn kimi_turn_error(event_name: &str, parsed: &payloads::KimiHookPayload) -> Option<AgentTurnError> {
    (event_name == "StopFailure").then(|| {
        let label = [&parsed.error_message, &parsed.error_type]
            .into_iter()
            .flatten()
            .find_map(|text| crate::agents::context::cap_turn_error_label(text));
        AgentTurnError::classified(Timestamp::now(), label, None)
    })
}

fn kimi_observation(
    adapter: &KimiAdapter,
    event_name: &str,
    payload: &Value,
    parsed: &payloads::KimiHookPayload,
    session_dir: Option<&Path>,
    ask_detail: Option<String>,
    login_env: &BTreeMap<String, String>,
) -> Option<AgentLifecycleObservation> {
    if matches!(event_name, "SubagentStart" | "SubagentStop") {
        return None;
    }
    if event_name == "TurnStarted"
        && (matches!(parsed.origin_kind.as_deref(), Some("user" | "retry"))
            || (parsed.origin_kind.as_deref() == Some("system_trigger")
                && parsed.origin_name.as_deref() == Some("subagent")))
    {
        return None;
    }
    if session_dir.is_some_and(|session| subagents::child_fired(session, event_name)) {
        debug!(
            target: "rimz::agent::lifecycle",
            kind = adapter.spec().kind,
            session_id = parsed.session_id.as_deref().unwrap_or(""),
            event = event_name,
            "suppressed child-fired Kimi hook from the main wire's boundaries",
        );
        return None;
    }
    let signal = kimi_root_signal(adapter, event_name, payload, parsed, ask_detail)?;
    let agent_id = parsed.session_id.clone().map(AgentSessionId::from);
    let mut observation =
        AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
    observation.task = sanitize_user_prompt(parsed.prompt.as_deref());
    observation.prompt = SanitizedPrompt::new(parsed.prompt.as_deref());
    if event_name == "SessionStart"
        && let Some(session_id) = parsed.session_id.as_deref()
    {
        observation.transcript_path =
            wire::wire_path(session_id, parsed.cwd.as_deref().map(Path::new), login_env)
                .map(|path| path.to_string_lossy().into_owned());
    }
    Some(observation)
}

fn kimi_root_signal(
    adapter: &KimiAdapter,
    event_name: &str,
    payload: &Value,
    parsed: &payloads::KimiHookPayload,
    ask_detail: Option<String>,
) -> Option<LifecycleSignal> {
    match event_name {
        "SessionStart" => Some(LifecycleSignal::Registered),
        "UserPromptSubmit" | "TurnStarted" => Some(LifecycleSignal::TurnStarted { turn_id: None }),
        "PreToolUse"
            if parsed.tool_name.as_deref() == Some("AskUserQuestion")
                && !parsed.question_background() =>
        {
            Some(LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind: super::AskKind::Question,
                ask_id: None,
                detail: ask_detail,
                native_key: parsed.tool_call_id.clone(),
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            })
        }
        "PermissionRequest" => {
            let kind = adapter
                .spec()
                .blocking_tool_kind(parsed.tool_name.as_deref())
                .unwrap_or(super::AskKind::Permission);
            let permission_tool = (kind == super::AskKind::Permission)
                .then(|| {
                    crate::agent_activity::ToolUse::from_parts(
                        parsed.tool_name.as_deref(),
                        parsed.tool_input.as_ref(),
                        parsed.cwd.as_deref(),
                    )
                })
                .flatten();
            Some(LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                ask_id: None,
                detail: ask_detail,
                native_key: parsed.tool_call_id.clone(),
                granted_mode: None,
                permission_tool,
                plan_excerpt: None,
            })
        }
        "PermissionResult" => Some(LifecycleSignal::AskResolved {
            native_key: parsed.tool_call_id.clone(),
        }),
        "PostToolUseFailure" => Some(LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: None,
            native_key: parsed.tool_call_id.clone(),
            turn_id: None,
        }),
        "PostToolUse" => Some(LifecycleSignal::ToolUsed {
            effect: adapter.spec().tool_effect(payload),
            name: None,
            native_key: parsed.tool_call_id.clone(),
            turn_id: None,
        }),
        "Stop" | "Interrupt" => Some(LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        }),
        "StopFailure" => Some(LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        }),
        "SessionEnd" => Some(LifecycleSignal::Ended),
        "PreCompact" => Some(LifecycleSignal::Compacting),
        "PostCompact" => Some(LifecycleSignal::CompactionEnded {
            auto: parsed.trigger.as_deref().map(|trigger| trigger == "auto"),
            failed: false,
            echo: false,
        }),
        _ => None,
    }
}

fn kimi_final_message(
    event_name: &str,
    parsed: &payloads::KimiHookPayload,
    login_env: &BTreeMap<String, String>,
) -> Option<String> {
    matches!(event_name, "Stop" | "StopFailure")
        .then(|| {
            let path = wire::wire_path(
                parsed.session_id.as_deref()?,
                parsed.cwd.as_deref().map(Path::new),
                login_env,
            )?;
            let lines = std::fs::read_to_string(path).ok()?;
            transcript::latest_assistant(&lines)
        })
        .flatten()
}

impl crate::agents::capabilities::CoreCapability for KimiAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &KIMI_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        use super::{AgentHookClass, ClassificationSample};
        let mut samples = super::hook_types::catalog_classification_corpus(KIMI_HOOKS);
        samples.extend([
            ClassificationSample::new(
                "PreToolUse",
                serde_json::json!({"session_id":"s","tool_name":"ExitPlanMode"}),
                AgentHookClass::Lifecycle,
                None,
            ),
            ClassificationSample::new(
                "PermissionRequest",
                serde_json::json!({"session_id":"s","tool_call_id":"r","tool_name":"ExitPlanMode","action":"Exit plan mode"}),
                AgentHookClass::AwaitingUser,
                Some(super::AskKind::PlanApproval),
            ),
        ]);
        super::AdapterConformance {
            classification: samples,
            spend: Some(super::SpendFixture {
                session_id: "s",
                file_name: "sessions/wd/s/agents/main/wire.jsonl",
                body: super::SpendFixtureBody::Jsonl(concat!(
                    "{\"type\":\"metadata\",\"protocol_version\":\"1.4\"}\n",
                    "{\"type\":\"usage.record\",\"time\":1770000000000,\"model\":\"moonshot/kimi-k2.5\",\"usage\":{\"inputOther\":100,\"output\":50,\"inputCacheRead\":10,\"inputCacheCreation\":5},\"usageScope\":\"turn\"}"
                )),
            }),
            context_model: vec![super::ContextModelFixture {
                effort: "high",
                producer: super::ContextModelProducer::Local {
                    agent_id: "s1",
                    files: vec![(
                        "sessions/wd/s1/agents/main/wire.jsonl",
                        concat!(
                            "{\"type\":\"metadata\",\"protocol_version\":\"1.4\"}\n",
                            "{\"type\":\"llm.request\",\"time\":1769999999000,\"provider\":\"moonshot\",\"model\":\"kimi-k2.5\",\"modelAlias\":\"kimi-code/kimi-for-coding\",\"thinkingEffort\":\"high\"}\n",
                            "{\"type\":\"usage.record\",\"time\":1770000000000,\"model\":\"moonshot/kimi-k2.5\",\"usageScope\":\"turn\",\"usage\":{\"inputOther\":100,\"output\":20}}\n",
                        ),
                    )],
                    home_env: &[],
                },
            }],
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::HookCapability for KimiAdapter {
    fn derive_subagent_observations(
        &self,
        input: crate::agents::SubagentSpawnInput<'_>,
    ) -> Vec<AgentLifecycleObservation> {
        wire::session_dir(input.parent_agent_id, None, input.login_env)
            .map(|session| subagents::derive_at(&session, input.parent_agent_id))
            .unwrap_or_default()
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let parsed: payloads::KimiHookPayload = decode_or_default(payload);
        let ask = kimi_ask_kind(self, event_name, &parsed);
        let questions = kimi_questions(event_name, &parsed);
        let mut decoded = decode_catalog_hook(KIMI_HOOKS, event_name, ask);
        decoded.set_routing(
            HookRouting::session(parsed.session_id.clone().map(Into::into))
                .with_worktree(parsed.cwd.clone()),
        );
        let ask_detail = if event_name == "PermissionRequest" {
            parsed.action.as_deref().and_then(non_empty_trimmed)
        } else {
            questions.first().map(|question| question.question.clone())
        };
        decoded.set_ask(questions, ask_detail.clone());
        if event_name == "PreToolUse" && ask.is_none() {
            decoded.set_tool_start(crate::agent_activity::ToolUse::from_parts(
                parsed.tool_name.as_deref(),
                parsed.tool_input.as_ref(),
                parsed.cwd.as_deref(),
            ));
        }
        let session_dir = matches!(
            event_name,
            "Stop" | "StopFailure" | "Interrupt" | "TurnStarted"
        )
        .then(|| wire::session_dir(parsed.session_id.as_deref()?, None, login_env))
        .flatten();
        let observation = kimi_observation(
            self,
            event_name,
            payload,
            &parsed,
            session_dir.as_deref(),
            ask_detail,
            login_env,
        );
        if let Some(observation) = observation {
            decoded.set_turn_error(kimi_turn_error(event_name, &parsed));
            decoded.set_final_message(kimi_final_message(event_name, &parsed, login_env));
            decoded.attach_lifecycle(observation);
        }
        Ok(decoded)
    }
}

impl crate::agents::capabilities::InstallationCapability for KimiAdapter {
    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&install::MANAGED_INTEGRATION)
    }
}

impl crate::agents::capabilities::LaunchCapability for KimiAdapter {
    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["KIMI_CODE_HOME"]
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        wire::kimi_home_from(
            env.get("KIMI_CODE_HOME").map(std::ffi::OsStr::new),
            env.get("HOME").map(std::ffi::OsStr::new),
        )
    }

    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::Frontmatter
    }

    fn configured_identity(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> (Option<String>, Option<String>) {
        (spend::configured_model(login_env), None)
    }

    fn launch_command(&self, extra_args: &[String], prompt: Option<&str>) -> Option<Vec<String>> {
        let mut argv = vec!["kimi".to_owned()];
        argv.extend(
            extra_args
                .iter()
                .filter(|arg| {
                    prompt.is_none() || !matches!(arg.as_str(), "--auto" | "--yolo" | "--plan")
                })
                .cloned(),
        );
        if let Some(prompt) = prompt.filter(|prompt| !prompt.is_empty()) {
            argv.extend([
                "--prompt".to_owned(),
                prompt.to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
            ]);
        }
        Some(argv)
    }
}

impl crate::agents::capabilities::TranscriptCapability for KimiAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<super::TranscriptMessage> {
        transcript::parse_messages(lines)
    }
}

impl crate::agents::capabilities::ContextCapability for KimiAdapter {
    fn local_context_refresh(
        &self,
        trigger: RefreshTrigger<'_>,
        ctx: &LocalContextRefreshCtx<'_>,
    ) -> Option<LocalContextRefresh> {
        if matches!(trigger, RefreshTrigger::Hook(event) if !matches!(event, "SessionStart" | "UserPromptSubmit" | "TurnStarted" | "Stop" | "StopFailure" | "Interrupt" | "PostToolUse" | "PostToolUseFailure" | "PostCompact" | "Notification"))
        {
            return None;
        }
        refresh_wire_context(ctx)
    }
}

impl crate::agents::capabilities::AccountCapability for KimiAdapter {
    fn probe_account(&self, _login_env: &BTreeMap<String, String>) -> super::account::AccountProbe {
        account::probe()
    }

    fn probe_account_usage(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> super::AccountUsageProbe {
        oauth_usage::probe()
    }
}

impl crate::agents::capabilities::SpendingCapability for KimiAdapter {
    fn spending_sources(
        &self,
        _login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        spending_sources_at(&wire::kimi_home())
    }

    fn session_spend_transcripts(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        self.session_transcript(session_id, prior_path, login_env)
            .map(|main| wire::session_wires(&main))
            .unwrap_or_default()
    }

    fn session_transcript(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        if let Some(path) = prior_path.filter(|path| valid_main_wire(path, session_id)) {
            return Some(path.to_path_buf());
        }
        wire::wire_path(session_id, None, login_env)
    }

    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&super::spending::SpendCursor>,
        prices: &super::PriceBook,
    ) -> super::spending::SpendParse {
        spend::parse(path, resume, prices)
    }
}

fn parse_questions(input: &Value) -> Option<Vec<AskQuestion>> {
    super::question::questions(input, super::question::PreviewPolicy::None)
}

fn refresh_wire_context(ctx: &LocalContextRefreshCtx<'_>) -> Option<LocalContextRefresh> {
    let path = KimiAdapter.session_transcript(
        ctx.agent_id,
        ctx.prior_transcript_path.map(Path::new),
        ctx.login_env,
    )?;
    let mut stat = TranscriptStat::from_path(&path)?;
    stat.companion = wire::session_wires(&path)
        .into_iter()
        .filter(|wire| wire != &path)
        .filter_map(|wire| TranscriptStat::from_path(&wire))
        .map(crate::agents::TranscriptCompanionStat::from)
        .reduce(|mut total, next| {
            total.len = total.len.saturating_add(next.len);
            (total.mtime_secs, total.mtime_nanos) =
                (total.mtime_secs, total.mtime_nanos).max((next.mtime_secs, next.mtime_nanos));
            total
        });
    refresh_wire_path(&path, ctx.agent_id, stat, ctx)
}

fn spending_sources_at(home: &Path) -> Vec<crate::agents::spending::SpendingSource> {
    crate::agents::spending::SpendingSource::tree(home.join("sessions"), "*/*/agents/*/wire.jsonl")
}

fn refresh_wire_path(
    path: &Path,
    session_id: &str,
    stat: TranscriptStat,
    ctx: &LocalContextRefreshCtx<'_>,
) -> Option<LocalContextRefresh> {
    let stat = ctx.changed_transcript(stat)?;
    let snapshot = wire::WireSnapshot::read(path)?;
    let records = snapshot.tail_records();
    let attribution = wire::effective_attribution(records);
    let configured =
        spend::configured_model(ctx.login_env).map(|model| wire::normalize_model_alias(&model));
    let model_id = attribution
        .display_model()
        .or_else(|| ctx.model_hint.map(wire::normalize_model_alias))
        .or(configured);
    let context_window_size = configured_context_window(model_id.as_deref()).or(Some(262_144));
    let tokens = match wire::latest_context_state(records) {
        wire::WireContextState::Step { call, observed_at } => {
            let observed_at = observed_at.unwrap_or_else(Timestamp::now);
            Some(
                AgentTokenUsage::from_reading(ContextReading::from_call(call, observed_at))
                    .with_context_window(context_window_size),
            )
        }
        wire::WireContextState::Cleared { observed_at } => {
            let observed_at = observed_at.unwrap_or_else(Timestamp::now);
            Some(
                AgentTokenUsage::from_reading(ContextReading::occupancy_only(
                    Occupancy::tokens(0),
                    OccupancyMeasure::ProviderFigure,
                    observed_at,
                ))
                .with_context_window(context_window_size),
            )
        }
        wire::WireContextState::Compacted {
            tokens_after: Some(tokens_after),
            observed_at,
        } => {
            let observed_at = observed_at.unwrap_or_else(Timestamp::now);
            Some(
                AgentTokenUsage::from_reading(ContextReading::occupancy_only(
                    Occupancy::tokens(tokens_after),
                    OccupancyMeasure::ProviderFigure,
                    observed_at,
                ))
                .with_context_window(context_window_size),
            )
        }
        wire::WireContextState::Compacted {
            tokens_after: None,
            observed_at,
        }
        | wire::WireContextState::Undone { observed_at } => {
            let observed_at = observed_at.unwrap_or_else(Timestamp::now);
            Some(AgentTokenUsage::cleared(observed_at).with_context_window(context_window_size))
        }
        wire::WireContextState::NoneYet => {
            Some(AgentTokenUsage::default().with_context_window(context_window_size))
        }
    };
    let prices = super::pricing::cached_book(ctx.shared_pricing_cache_path);
    let mut spend = spend::parse_snapshot(path, &snapshot, &prices);
    for child in wire::session_wires(path)
        .into_iter()
        .filter(|wire| wire != path)
    {
        spend
            .entries
            .extend(spend::parse(&child, None, &prices).entries);
    }
    let cost = super::spending::session_cost_from_entries(&spend.entries, session_id);
    let session_preview = path
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(wire::session_title);
    Some(LocalContextRefresh {
        context: LocalContextPatch {
            session_preview: session_preview.map_or(FieldPatch::Keep, FieldPatch::Set),
            model_id: model_id.map_or(FieldPatch::Keep, FieldPatch::Set),
            effort: attribution
                .thinking_effort
                .map_or(FieldPatch::Keep, FieldPatch::Set),
            tokens: LocalTokenPatch::PreserveEstablished(tokens),
            cost: cost.map_or(FieldPatch::Keep, FieldPatch::Set),
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: Some(path.to_string_lossy().into_owned()),
        transcript_stat: Some(stat),
        ..LocalContextRefresh::default()
    })
}

fn valid_main_wire(path: &Path, session_id: &str) -> bool {
    path.is_file()
        && path.file_name().is_some_and(|name| name == "wire.jsonl")
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "main")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|name| name == "agents")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            == Some(session_id)
}

fn configured_context_window(model_hint: Option<&str>) -> Option<u64> {
    let path = install::config_path().ok()?;
    configured_context_window_at(&path, model_hint)
}

fn configured_context_window_at(path: &Path, model_hint: Option<&str>) -> Option<u64> {
    let text = std::fs::read_to_string(path).ok()?;
    let root: toml::Table = toml::from_str(&text).ok()?;
    let alias = model_hint
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .or_else(|| root.get("default_model").and_then(toml::Value::as_str))?;
    let model = root
        .get("models")
        .and_then(toml::Value::as_table)?
        .get(alias)?
        .as_table()?;
    model
        .get("overrides")
        .and_then(toml::Value::as_table)
        .and_then(|overrides| overrides.get("max_context_size"))
        .or_else(|| model.get("max_context_size"))
        .and_then(toml::Value::as_integer)
        .and_then(|value| u64::try_from(value).ok())
}

// Capabilities this agent has no behavior for; every method keeps its
// default from `agents::capabilities`.
impl crate::agents::capabilities::RuntimeControlCapability for KimiAdapter {}
impl crate::agents::capabilities::SessionCapability for KimiAdapter {}

#[cfg(test)]
mod tests;
