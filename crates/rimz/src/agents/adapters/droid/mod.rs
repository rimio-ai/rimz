//! Factory Droid native-hook adapter.
//!
//! Droid's stock hooks expose basic session, turn, tool, and compaction
//! lifecycle. Its version-pinned private session files add current/cumulative
//! usage, model, effort, and native-question enrichment; the wire still carries
//! no durable asks, error outcome, subagent identity, or account surface.

mod config;
mod install;
mod payloads;
mod process;
mod spend;
mod transcript;

use crate::agents::capabilities::*;
use crate::agents::context::reading::{ChannelReadingShape, ContextReading, ContextReadingShape};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use self::install::{MANAGED_SOURCE, droid_settings_path};
use self::payloads::{
    DroidNotification, DroidNotificationType, parse_notification, parse_session_start,
    parse_user_prompt_submit,
};
#[cfg(test)]
use super::AgentHookClass;
use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, ConcernCoverage, CoverageAnnotations,
    DecoderObservations, HookContextReply, HookCoverage, HookInstallSupport, LifecycleAnnotations,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, ThreadKey, ToolClassification,
    TurnLifecycleReadiness, UserCoverage,
};
use super::hook_types::{HookEventSpec, SessionSource, decode_catalog_hook};
use super::lifecycle::{AskKind, LifecycleSignal};
use super::{
    AgentLifecycleObservation, AgentTokenUsage, FieldPatch, HookOutput, HookRouting,
    LocalContextPatch, LocalContextRefresh, LocalContextRefreshCtx, LocalTokenPatch,
    RefreshTrigger, Result, SanitizedPrompt, SessionOrigin, TranscriptMessage, TranscriptPage,
    TranscriptPosition, TurnSettle, TurnSettleOutcome, optional_payload_string,
    read_transcript_lines, sanitize_user_prompt,
};
#[cfg(test)]
use crate::agents::PermissionMode;
use crate::ids::AgentSessionId;

static DROID_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "droid",
    aliases: &[],
    display_name: "Droid",
    brand: Brand {
        emblem: None,
        color: 252,
        color_rgb: (0xd8, 0xd8, 0xd8),
    },
    plan_label: PlanLabel::TitleCaseOnly,
    plan_capacities: None,
    sub_providers: &[],
    expected_windows: &[],
    tools: ToolClassification {
        input_key: None,
        mutating: &["Create", "Edit", "ApplyPatch", "Execute"],
        editing: &["Create", "Edit", "ApplyPatch"],
        blocking: &[],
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
        context_reading: ContextReadingShape::Uniform(ChannelReadingShape::Call),
        hook_install: HookInstallSupport::Managed,
        authoritative_account_spend: false,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Replace,
        account_login_surface: false,
        hook_context: Some(HookContextReply::HookSpecificOutput { event_name: false }),
        prompt_context: false,
        // Droid draws its own permission and question prompts; `Notification`
        // announces them without an id or options, so the pane stays the
        // answer surface.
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
        direct_account_usage: false,
        same_pane_session: super::SamePaneSessionPolicy::KeepPrimary,
        remote_control: RemoteControlCapability {
            pane_sessions: false,
            background_sessions: false,
        },
        request_start_record: RequestStartRecord::Unrecorded,
        observations: DecoderObservations {
            pre_tool_activity: false,
            current_tool: false,
            permission_tool: false,
            plan_body: false,
            plan_approval_ask: false,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: false,
            session_end_reason: false,
            request_retry: false,
            native_child_lifecycle: false,
            native_child_outcome: false,
            native_child_cost: false,
            background_shells: false,
            background_scripts: false,
        },
    },
    coverage: DROID_COVERAGE,
    user_coverage: DROID_USER_COVERAGE,
    lifecycle_hooks: DROID_LIFECYCLE_HOOKS,
    default_context_window: None,
    default_model: None,
    process_names: &["droid"],
    bin_names: &["droid"],
    bin_identity: None,
    extra_bin_dirs: &[],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        picker: Some(&["droid", "--resume"]),
        definitions: crate::agents::definition::DefinitionSpec::EMPTY,
        program: Some("droid"),
        fixed_args: &[],
        prompt: super::PromptStyle::PositionalAfterDoubleDash,
        resume: Some(super::SessionCommand {
            before_id: &["droid", "--resume"],
            after_id: &[],
        }),
        fork: Some(super::SessionCommand {
            before_id: &["droid", "--fork"],
            after_id: &[],
        }),
        permission: super::LaunchPermissionArgs {
            ask: &[],
            auto: &["--auto", "medium"],
            yolo: &[],
            plan: &["--use-spec"],
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Unsupported,
            fast: super::FastSwitch::Unsupported {
                fix: "toggle /fast inside the session",
                off_fix: Some("toggle /fast off inside the session"),
            },
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: None,
        compact: Some(super::CompactRecipe {
            token: "/compress",
            guidance: super::CompactGuidance::Trailing,
            continuation: super::CompactContinuation::SeparatePrompt,
            mid_turn: super::CompactMidTurn::InterruptThenCommand,
        }),
    },
};

const DROID_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "SessionStart/UserPromptSubmit/Stop",
    },
    permission: ConcernCoverage::Wired {
        via: "Notification:permission_prompt",
    },
    plan_approval: ConcernCoverage::Partial {
        via: "Notification:permission_prompt",
        gap: "the spec-mode exit shares the tool confirmation and reads as a permission",
    },
    user_question: ConcernCoverage::Wired {
        via: "Notification:elicitation_dialog",
    },
    answer: ConcernCoverage::Unsupported {
        reason: "Notification carries no request id or options; answer in the Droid pane",
    },
    compaction: ConcernCoverage::Partial {
        via: "PreCompact opens; the next lifecycle signal closes the bracket",
        gap: "in-place compaction fires no completion hook; the head lifts on the next signal or after 90 s",
    },
    subagents: ConcernCoverage::Unsupported {
        reason: "SubagentStop carries no child identity",
    },
    launch_reminders: ConcernCoverage::Wired {
        via: "--append-system-prompt",
    },
    background_parking: ConcernCoverage::Unsupported {
        reason: "no background-task parking",
    },
    background_shells: ConcernCoverage::Unsupported {
        reason: "background shells are not mapped",
    },
    session_end: ConcernCoverage::Wired { via: "SessionEnd" },
    idle_notification: ConcernCoverage::Partial {
        via: "Notification:idle_prompt after a user interrupt",
        gap: "no idle-timeout Notification nudge",
    },
    context_usage: ConcernCoverage::Wired {
        via: "v2 session settings lastCallTokenUsage/tokenUsage plus exact configured/model capacity",
    },
    realtime_cost: ConcernCoverage::Partial {
        via: "v2 session tokenUsage priced through an exact canonical model id",
        gap: "local USD is estimated rather than authoritative provider billing",
    },
    rich_context: ConcernCoverage::Partial {
        via: "v2 session settings plus typed custom-model configuration and current-call usage",
        gap: "no authoritative USD, account, or quota metadata",
    },
    hook_install: ConcernCoverage::Wired {
        via: "~/.factory/settings.json",
    },
    account_spend: ConcernCoverage::Unsupported {
        reason: "no machine-readable auth or usage surface",
    },
    tool_stats: ConcernCoverage::Unsupported {
        reason: "tool statistics are not integrated for this adapter",
    },
    remote_control: ConcernCoverage::Unsupported {
        reason: "no remote-control surface",
    },
};

const DROID_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "the card follows the session from start through every turn to close",
    },
    live: CapabilityLevel::Partial {
        shows: "context fill against the exact model capacity, tokens, and dollars",
        limit: "the dollar figure is RimZ's estimate rather than provider billing",
    },
    history: CapabilityLevel::Partial {
        shows: "past sessions read end to end from Droid's own session store",
        limit: "no account spend, so Droid stays out of the rimz stats dollars",
    },
    account: CapabilityLevel::Unsupported {
        reason: "Droid publishes no readable login, plan, or quota",
    },
    ask: CapabilityLevel::Full {
        note: "permission and question prompts reach rimz asks; answer in Droid's pane",
    },
    subagents: CapabilityLevel::Unsupported {
        reason: "Droid's subagent signal carries no child identity to nest",
    },
};

const DROID_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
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
        event: "Notification",
    },
    subagent_started: HookCoverage::Absent {
        reason: "no child identity",
    },
    subagent_stopped: HookCoverage::Absent {
        reason: "no child identity",
    },
    compacting: HookCoverage::Native {
        event: "PreCompact",
    },
    compaction_ended: HookCoverage::Derived {
        via: "SessionStart:compact after /handoff; else next lifecycle signal in step + display-window expiry",
        gap: "in-place compaction fires no end event",
    },
    ended: HookCoverage::Native {
        event: "SessionEnd",
    },
    lost: HookCoverage::Derived {
        via: "rimz exec wrapper",
        gap: "native hooks do not report mux-session death",
    },
};

const DROID_HOOK_TIMEOUT_SECS: u64 = 2;
const DROID_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle("SessionStart", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle("UserPromptSubmit", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle("PostToolUse", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::blocking(
        "Notification",
        r#"{"session_id":"sess-1","notification_type":"permission_prompt"}"#,
        AskKind::Permission,
    )
    .with_lifecycle_fallback(),
    HookEventSpec::lifecycle("Stop", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle("PreCompact", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle("SessionEnd", r#"{"session_id":"sess-1"}"#).session_ended(),
];
const RIMZ_HOOK_COMMAND: &str = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source droid";
const RIMZ_HOOK_MARKER: &str = "rimz hooks feed --source droid";

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct DroidAdapter;

impl crate::agents::capabilities::CoreCapability for DroidAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &DROID_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        let mut samples = super::hook_types::catalog_classification_corpus(DROID_HOOKS);
        samples.extend([
            super::ClassificationSample::new(
                "SessionStart",
                serde_json::json!({"session_id": "sess-1", "source": "compact"}),
                AgentHookClass::Lifecycle,
                None,
            ),
            super::ClassificationSample::new(
                "Notification",
                serde_json::json!({"session_id": "sess-1", "notification_type": "elicitation_dialog"}),
                AgentHookClass::AwaitingUser,
                Some(AskKind::Question),
            ),
            super::ClassificationSample::new(
                "Notification",
                serde_json::json!({"session_id": "sess-1", "notification_type": "idle_prompt"}),
                AgentHookClass::Lifecycle,
                None,
            ),
        ]);
        super::AdapterConformance {
            classification: samples,
            spend: Some(super::SpendFixture {
                session_id: "droid-conformance",
                file_name: "droid-conformance.settings.json",
                body: super::SpendFixtureBody::Jsonl(
                    r#"{"model":"gpt-5","tokenUsage":{"inputTokens":100,"outputTokens":20,"cacheCreationTokens":10,"cacheReadTokens":30,"thinkingTokens":5}}"#,
                ),
            }),
            context_model: vec![super::ContextModelFixture {
                effort: "high",
                producer: super::ContextModelProducer::Local {
                    agent_id: "droid-conformance",
                    files: vec![
                        (
                            "droid-conformance.jsonl",
                            "{\"type\":\"session_start\",\"version\":2,\"cwd\":\"/work\"}\n",
                        ),
                        (
                            "droid-conformance.settings.json",
                            r#"{"model":"gpt-5","reasoningEffort":"high"}"#,
                        ),
                    ],
                    home_env: &[],
                },
            }],
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::LaunchCapability for DroidAdapter {
    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn config_home(&self, env: &std::collections::BTreeMap<String, String>) -> Option<PathBuf> {
        env.get("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join(".factory"))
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

impl crate::agents::capabilities::HookCapability for DroidAdapter {
    fn hook_ingress(&self, pid: Option<u32>) -> super::HookIngressDecision {
        let Some(pid) = pid else {
            return super::HookIngressDecision::Accept(super::HookIngressAcceptance::agent(None));
        };
        match process::hook_process_disposition(pid) {
            process::HookProcessDisposition::StockTui => {
                super::HookIngressDecision::Ignore(super::HookIngressIgnoreReason::DroidStockTui)
            }
            process::HookProcessDisposition::InternalWorker { owner_pid }
            | process::HookProcessDisposition::Standalone { owner_pid } => {
                super::HookIngressDecision::Accept(super::HookIngressAcceptance::agent(Some(
                    owner_pid,
                )))
            }
        }
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        _login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let notification = (event_name == "Notification").then(|| parse_notification(payload));
        let mut decoded = decode_catalog_hook(
            DROID_HOOKS,
            event_name,
            notification.as_ref().and_then(DroidNotification::ask_kind),
        );
        let session_start = parse_session_start(payload);
        // A `/handoff` successor's `SessionStart:compact` names the session it
        // replaced; its close belongs to the session whose `PreCompact` opened
        // the bracket.
        let compacted_id = (event_name == "SessionStart")
            .then(|| session_start.compacted_session_id().map(ToOwned::to_owned))
            .flatten();
        let agent_id = compacted_id
            .clone()
            .or_else(|| optional_payload_string(payload, &["session_id"]));
        decoded.set_routing(HookRouting::session(
            agent_id.as_deref().map(AgentSessionId::from),
        ));
        let signal = match event_name {
            "Notification" => match notification.as_ref().and_then(notification_signal) {
                Some(signal) => signal,
                None => return Ok(decoded),
            },
            "SessionStart" => session_start.source.session_start_signal(),
            "UserPromptSubmit" => LifecycleSignal::TurnStarted { turn_id: None },
            "PostToolUse" => LifecycleSignal::ToolUsed {
                effect: self.spec().tool_effect(payload),
                name: None,
                native_key: None,
                turn_id: None,
            },
            "Stop" => LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: false,
                turn_id: None,
            },
            "PreCompact" => LifecycleSignal::Compacting,
            "SessionEnd" => LifecycleSignal::Ended,
            _ => return Ok(decoded),
        };
        let mut observation =
            AgentLifecycleObservation::new(agent_id.as_deref().map(AgentSessionId::from), signal)
                .with_worktree_from_payload(payload);
        if event_name == "UserPromptSubmit" {
            let prompt = parse_user_prompt_submit(payload).prompt;
            observation.task = sanitize_user_prompt(prompt.as_deref());
            observation.prompt = SanitizedPrompt::new(prompt.as_deref());
        }
        // The handoff successor's transcript must not repoint the compacted row.
        observation.transcript_path = compacted_id
            .is_none()
            .then(|| optional_payload_string(payload, &["transcript_path"]))
            .flatten();
        if let Some(path) = observation.transcript_path.as_deref() {
            let (model, effort) = transcript::identity(Path::new(path));
            observation.launch.model = model;
            observation.launch.effort = effort;
        }
        if matches!(observation.signal, LifecycleSignal::Registered)
            && matches!(
                session_start.source,
                SessionSource::Startup | SessionSource::Clear
            )
        {
            observation.origin = Some(SessionOrigin::Fresh);
        }
        decoded.set_final_message(
            (event_name == "Stop")
                .then_some(observation.transcript_path.as_deref())
                .flatten()
                .and_then(|path| transcript::last_assistant_message(Path::new(path))),
        );
        decoded.attach_lifecycle(observation);
        Ok(decoded)
    }
}

fn notification_signal(notification: &DroidNotification) -> Option<LifecycleSignal> {
    if notification.notification_type == Some(DroidNotificationType::IdlePrompt) {
        return Some(LifecycleSignal::TurnInterrupted { turn_id: None });
    }
    Some(LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind: notification.ask_kind()?,
        ask_id: None,
        detail: notification.message.clone(),
        native_key: None,
        granted_mode: None,
        permission_tool: None,
        plan_excerpt: None,
    })
}

impl crate::agents::capabilities::InstallationCapability for DroidAdapter {
    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&MANAGED_SOURCE)
    }
}

impl crate::agents::capabilities::TranscriptCapability for DroidAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        transcript::parse_messages(lines)
    }

    fn stream_assistant_messages(&self, new_lines: &str) -> Vec<String> {
        transcript::parse_assistant_suffix(new_lines)
    }

    fn transcript_position(
        &self,
        path: &Path,
        _session_id: Option<&AgentSessionId>,
    ) -> Option<TranscriptPosition> {
        transcript::supported_file(path)
            .then(|| std::fs::metadata(path).ok())
            .flatten()
            .map(|meta| TranscriptPosition::new(meta.len()))
    }

    fn read_assistant_transcript_page(
        &self,
        path: &Path,
        _session_id: Option<&AgentSessionId>,
        position: TranscriptPosition,
    ) -> Option<TranscriptPage> {
        if !transcript::supported_file(path) {
            return None;
        }
        let (bytes, next) = read_transcript_lines(path, position.get())?;
        Some(TranscriptPage {
            next: TranscriptPosition::new(next),
            messages: transcript::parse_assistant_suffix(&String::from_utf8_lossy(&bytes)),
        })
    }
}

impl crate::agents::capabilities::ContextCapability for DroidAdapter {
    fn local_context_refresh(
        &self,
        _trigger: RefreshTrigger<'_>,
        ctx: &LocalContextRefreshCtx<'_>,
    ) -> Option<LocalContextRefresh> {
        let source = ctx
            .current_transcript_path
            .or(ctx.prior_transcript_path)
            .map(Path::new)?;
        let refresh = transcript::telemetry(source, ctx.prior_transcript_stat)?;
        let raw_model = refresh.telemetry.model.as_deref().map(str::trim);
        let resolved = raw_model
            .filter(|model| model.starts_with("custom:"))
            .and_then(|model| {
                let user_settings = droid_settings_path(ctx.login_env).ok()?;
                config::resolve_custom_model_from_cwd(
                    model,
                    refresh.session_cwd.as_deref()?,
                    &user_settings,
                )
            });
        let model_id = match raw_model {
            Some(model) if !model.starts_with("custom:") && !model.is_empty() => {
                Some(model.to_owned())
            }
            _ => resolved.as_ref().map(|model| model.model_id.clone()),
        };
        let model_display_name = resolved
            .as_ref()
            .map(|model| model.display_name.clone())
            .or_else(|| {
                raw_model
                    .and_then(super::model_display::strip_factory_custom_selector)
                    .map(str::to_owned)
            });
        let prices = super::pricing::cached_book(ctx.shared_pricing_cache_path);
        let context_window_size = resolved
            .as_ref()
            .and_then(|model| model.max_context_limit)
            .or_else(|| {
                model_id
                    .as_deref()
                    .and_then(|model| prices.exact_price(model))
                    .and_then(|price| price.max_input_tokens)
            });
        let cost = spend::live_cost(
            model_id.as_deref(),
            refresh.telemetry.session_usage.as_ref(),
            &prices,
        );
        let tokens = if let Some(compacted_at) = refresh.telemetry.compacted_at {
            let mut tokens = AgentTokenUsage::cleared(compacted_at);
            tokens.context_window_size = context_window_size;
            tokens.session_usage = refresh.telemetry.session_usage;
            Some(tokens)
        } else if let Some(call) = refresh.telemetry.current_call {
            let observed_at = refresh
                .telemetry
                .last_call_observed_at
                .unwrap_or_else(jiff::Timestamp::now);
            let mut tokens =
                AgentTokenUsage::from_reading(ContextReading::from_call(call, observed_at));
            tokens.context_window_size = context_window_size;
            tokens.session_usage = refresh.telemetry.session_usage;
            Some(tokens)
        } else if context_window_size.is_some() || refresh.telemetry.session_usage.is_some() {
            let mut tokens = AgentTokenUsage::default();
            tokens.context_window_size = context_window_size;
            tokens.session_usage = refresh.telemetry.session_usage;
            Some(tokens)
        } else {
            None
        };
        Some(LocalContextRefresh {
            context: LocalContextPatch {
                model_id: model_id.map_or(FieldPatch::Clear, FieldPatch::Set),
                model_display_name: model_display_name.map_or(FieldPatch::Clear, FieldPatch::Set),
                effort: refresh
                    .telemetry
                    .reasoning_effort
                    .map_or(FieldPatch::Keep, FieldPatch::Set),
                tokens: LocalTokenPatch::ReplaceCurrentPreservingSession(tokens),
                cost: cost.map_or(FieldPatch::Clear, FieldPatch::Set),
                settle: refresh
                    .telemetry
                    .native_permission_wait
                    .map_or(FieldPatch::Clear, |at| {
                        FieldPatch::Set(TurnSettle::new(at, TurnSettleOutcome::NativeWait))
                    }),
                ..LocalContextPatch::authoritative_current()
            },
            transcript_path: Some(refresh.transcript_path.to_string_lossy().into_owned()),
            transcript_stat: Some(refresh.stat),
            ..LocalContextRefresh::default()
        })
    }
}

impl crate::agents::capabilities::SpendingCapability for DroidAdapter {
    fn session_transcript(
        &self,
        _session_id: &str,
        prior_path: Option<&Path>,
        _login_env: &std::collections::BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        let prior = prior_path?;
        let settings = transcript::settings_path(prior)?;
        settings.is_file().then_some(settings)
    }

    fn parse_spend(
        &self,
        path: &Path,
        _resume: Option<&super::spending::SpendCursor>,
        prices: &super::PriceBook,
    ) -> super::spending::SpendParse {
        spend::parse(path, prices)
    }
}

// Capabilities this agent has no behavior for; every method keeps its
// default from `agents::capabilities`.
impl crate::agents::capabilities::AccountCapability for DroidAdapter {}
impl crate::agents::capabilities::RuntimeControlCapability for DroidAdapter {}
impl crate::agents::capabilities::SessionCapability for DroidAdapter {}

#[cfg(test)]
mod tests;
