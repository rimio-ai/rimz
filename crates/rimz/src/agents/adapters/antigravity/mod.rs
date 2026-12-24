mod agent_file;
mod budget;
mod folder_trust;
mod install;
mod payloads;
mod permissions;
mod session;
mod spend;
mod statusline;
mod usage;
impl crate::agents::capabilities::RuntimeControlCapability for AntigravityAdapter {}

#[cfg(test)]
mod tests;

use crate::agents::capabilities::*;
use std::collections::BTreeMap;

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

use super::AgentHookClass;
use super::answer::{DecisionOffer, DecisionOption, StaticAnswerStep};
use super::context::reading::{ChannelReadingShape, ContextReadingShape, OccupancyMeasure};
use super::definition::{
    AgentSpec, Brand, Capabilities, DecoderObservations, HookContextReply, HookInstallSupport,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanCapacities, PlanCapacity, PlanLabel,
    RealtimeCostReconciliation, RemoteControlCapability, RequestStartRecord, SamePaneSessionPolicy,
    ThreadKey, ToolClassification, TurnLifecycleReadiness,
};
use super::hook_types::{
    HookEventSpec, PROVIDER_PERMISSION_ASK_EVENT, PROVIDER_REST_EVENT, decode_catalog_hook,
};
use super::lifecycle::{AskKind, LifecycleSignal, ToolEffect};
use super::{
    AgentLifecycleObservation, AgentTurnError, AnswerActions, BackgroundShellReport,
    ClassifiedHook, HookOutput, HookRouting, LocalSessionObservation, PermissionDecision, Result,
    SanitizedPrompt, SpawnedSubagent, SubagentCorrelation, SubagentCorrelationInput,
    SubagentSpawnInput, TranscriptMessage, TurnErrorClass, non_empty_trimmed,
};
#[cfg(test)]
use crate::agents::PermissionMode;
use crate::config::tiers::ModelTier;
use session::{PromptEvidence, PromptRead};

const HOOK_TIMEOUT_SECS: u64 = 5;
const RIMZ_HOOK_MARKER: &str = "rimz hooks feed --source antigravity";
const RIMZ_STATUS_LINE_MARKER: &str = "rimz statusline feed --source antigravity";
const STATUS_LINE_COMMAND: &str =
    "RIMZ_AGENT_PID=$PPID exec rimz statusline feed --source antigravity";
const COMPACT_COMMAND: &str = "/compact";
const MCP_SERVER_NAME: &str = "rimz_tools";
const ADD_DIR_FLAG: &str = "--add-dir";
const SANDBOX_FLAG: &str = "--sandbox";
const SKIP_PERMISSIONS_FLAG: &str = "--dangerously-skip-permissions";
const MOUNTED_LOGIN_FILES: [MountedLoginFile; 2] = [
    MountedLoginFile {
        name: "antigravity-oauth-token",
        required: true,
    },
    MountedLoginFile {
        name: "installation_id",
        required: false,
    },
];
const ASK_SETTINGS: [&str; 2] = ["--settings", r#"{"agentMode":""}"#];
const PERMISSION_OFFER: DecisionOffer<PermissionDecision> = DecisionOffer {
    decision: PermissionDecision::Allow,
    option: DecisionOption {
        label: "allow",
        description: None,
        caution: None,
    },
    steps: &[StaticAnswerStep::Text("1")],
    pane_actions: "deny and persistent grants",
};
const ANSWER_ACTIONS: AnswerActions = AnswerActions {
    permission: Some(&PERMISSION_OFFER),
    plan_approval: None,
    question: None,
};
struct AntigravityHook {
    pub(super) hook: HookEventSpec,
    pub(super) config_event: &'static str,
    pub(super) config_matcher: Option<&'static str>,
    pub(super) command: &'static str,
}

const ANTIGRAVITY_HOOKS: [AntigravityHook; 6] = [
    AntigravityHook {
        hook: HookEventSpec::lifecycle(
            "PreInvocation",
            r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl","invocationNum":0}"#
        )
        .progress(),
        config_event: "PreInvocation",
        config_matcher: None,
        command: "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event PreInvocation",
    },
    AntigravityHook {
        hook: HookEventSpec::lifecycle(
            "PostToolUse:edit",
            r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl"}"#
        )
        .progress(),
        config_event: "PostToolUse",
        config_matcher: Some(
            "^(write_to_file|replace_file_content|multi_replace_file_content|write_file|edit_file)$",
        ),
        command: "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event PostToolUse:edit",
    },
    AntigravityHook {
        hook: HookEventSpec::lifecycle(
            "PostToolUse:mutating",
            r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl"}"#
        )
        .progress(),
        config_event: "PostToolUse",
        config_matcher: Some("^(run_command|run_workflow|call_mcp_tool)$"),
        command: "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event PostToolUse:mutating",
    },
    AntigravityHook {
        hook: HookEventSpec::lifecycle(
            "PostToolUse:observed",
            r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl"}"#
        )
        .progress(),
        config_event: "PostToolUse",
        config_matcher: Some(
            "^(view_file|read_file|list_dir|find_by_name|grep_search|search_web|read_url_content|manage_task|schedule|list_permissions|ask_permission|invoke_subagent|define_subagent|send_message|manage_subagents|ask_question|generate_image|manage_inbox|read_resource|browser_.*)$",
        ),
        command: "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event PostToolUse:observed",
    },
    AntigravityHook {
        hook: HookEventSpec::lifecycle(
            "PostInvocation",
            r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl"}"#
        )
        .progress(),
        config_event: "PostInvocation",
        config_matcher: None,
        command: "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event PostInvocation",
    },
    AntigravityHook {
        hook: HookEventSpec::lifecycle(
            "Stop",
            r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl","fullyIdle":true,"terminationReason":"model_stop"}"#
        )
        .progress(),
        config_event: "Stop",
        config_matcher: None,
        command: "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source antigravity --event Stop",
    },
];

const fn antigravity_event_names<const N: usize>(
    hooks: &[AntigravityHook; N],
) -> [&'static str; N] {
    let mut names = [""; N];
    let mut index = 0;
    while index < N {
        names[index] = hooks[index].hook.event;
        index += 1;
    }
    names
}

const ANTIGRAVITY_EVENT_NAMES: [&str; 6] = antigravity_event_names(&ANTIGRAVITY_HOOKS);

static ANTIGRAVITY_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Settings {
        translate: permissions::translate,
    },
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "antigravity",
    aliases: &["agy"],
    display_name: "Antigravity",
    brand: Brand {
        emblem: None,
        color: 33,
        color_rgb: (0x42, 0x85, 0xf4),
    },
    plan_label: PlanLabel::TitleCaseOnly,
    plan_capacities: Some(PlanCapacities {
        unit: "google_ai_pro_week_percent",
        plans: &[
            PlanCapacity {
                key: "pro",
                tiers: &["Google AI Pro"],
                units: 100,
            },
            PlanCapacity {
                key: "ultra",
                tiers: &["Google AI Ultra"],
                units: 2000,
            },
        ],
    }),
    expected_windows: &[],
    tools: ToolClassification {
        input_key: None,
        mutating: &[
            "write_to_file",
            "replace_file_content",
            "multi_replace_file_content",
            "write_file",
            "edit_file",
            "run_command",
            "run_workflow",
            "call_mcp_tool",
        ],
        editing: &[
            "write_to_file",
            "replace_file_content",
            "multi_replace_file_content",
            "write_file",
            "edit_file",
        ],
        blocking: &[],
    },
    capabilities: Capabilities {
        turn_lifecycle: TurnLifecycleReadiness::Ready,
        native_signals: NativeLifecycleSignals {
            turn_started: true,
            turn_ended: true,
            tool_used: true,
            awaiting_input: false,
            compaction_ended: true,
        },
        observes_compaction: true,
        reads_live_context: true,
        context_reading: ContextReadingShape::Uniform(ChannelReadingShape::ProviderAndCall {
            occupancy_only_measure: OccupancyMeasure::ProviderFigure,
        }),
        hook_install: HookInstallSupport::Managed,
        authoritative_account_spend: false,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Supplement,
        account_login_surface: true,
        hook_context: Some(HookContextReply::InjectedSystemMessage {
            event: "PreInvocation",
        }),
        prompt_context: false,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: true,
        context_lags_compaction: true,
        lifecycle_reports_fill: false,
        registers_lazily: true,
        reports_start_on_resume: false,
        local_session_discovery: LocalSessionDiscovery::PerPane,
        daemon_hooked_sessions: false,
        transcript_origin_override: false,
        direct_account_usage: true,
        same_pane_session: SamePaneSessionPolicy::FollowLatest,
        remote_control: RemoteControlCapability {
            pane_sessions: false,
            background_sessions: false,
        },
        request_start_record: RequestStartRecord::Unrecorded,
        allows_scenario_set_model: true,
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: false,
            permission_tool: false,
            plan_body: false,
            plan_approval_ask: false,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: true,
            session_end_reason: false,
            request_retry: false,
            native_child_lifecycle: true,
            native_child_outcome: true,
            native_child_cost: false,
            background_shells: true,
            background_scripts: false,
        },
    },
    default_context_window: None,
    default_model: None,
    process_names: &["agy"],
    bin_names: &["agy"],
    bin_identity: None,
    extra_bin_dirs: &[".local/bin"],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        definitions: crate::agents::definition::DefinitionSpec {
            models: MODELS,
            prefixes: &["gemini-"],
            foreign_prefixes: &[("claude-", "high")],
            home_series: Some("Gemini"),
            line_names: &["Neon", "Helium", "Hydrogen", "Argon", "Carbon"],
            tools: crate::agents::definition::DefinitionTools::RequiredFile(
                agent_file::render_definition_tools,
            ),
            ..crate::agents::definition::DefinitionSpec::EMPTY
        },
        program: Some("agy"),
        fixed_args: &[],
        prompt: super::PromptStyle::Flag("--prompt-interactive"),
        resume: Some(super::SessionCommand {
            before_id: &["agy", "--conversation"],
            after_id: &[],
        }),
        fork: None,
        permission: super::LaunchPermissionArgs {
            ask: &ASK_SETTINGS,
            auto: &["--mode", "auto"],
            yolo: &[SKIP_PERMISSIONS_FLAG],
            plan: &["--mode", "plan"],
            auto_approve: super::AutoApproveSupport::DelayedPress,
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Unsupported,
            model: Some(super::StaticPresetMatcher::Flag(&["--model"])),
            effort: Some(super::StaticPresetMatcher::ValueFlag {
                flags: &["--effort"],
                values: PRESET_EFFORT_LEVELS,
            }),
            system_prompt_file: Some(super::StaticPresetMatcher::AgentFile(
                agent_file::AGENT_FLAG,
            )),
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: Some(super::DeliverRecipes {
            send_now: Some(&[
                crate::pane::keys::KeyStep::now(crate::pane::keys::NamedKey::Enter),
                crate::pane::keys::KeyStep::after_ms(1000, crate::pane::keys::NamedKey::AltM),
            ]),
            queue: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Enter,
            )]),
            slash_command: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Enter,
            )]),
            interrupt: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Escape,
            )]),
        }),
        compact: Some(super::CompactRecipe {
            token: COMPACT_COMMAND,
            guidance: super::CompactGuidance::Bare,
            continuation: super::CompactContinuation::InlineNextPrompt,
            mid_turn: super::CompactMidTurn::Steer,
        }),
    },
};

const MODELS: &[crate::agents::definition::DefinitionModel] = &[
    gemini("helium", "gemini-helium", "xhigh", ModelTier::Junior),
    gemini("hydrogen", "gemini-4-hydrogen", "xhigh", ModelTier::Junior),
    gemini("neon", "gemini-4-neon", "xhigh", ModelTier::Senior),
    gemini("carbon", "gemini-4-carbon", "high", ModelTier::Senior),
    gemini("argon", "gemini-4-argon", "high", ModelTier::Senior),
    gemini("flash", "gemini-3.8-flash", "high", ModelTier::Intern),
    orchestrator("gemini-pro-orchestrator-neon"),
    orchestrator("gemini-pro-orchestrator"),
    orchestrator("gemini-pro-orchestrator-argon"),
];

const fn gemini(
    name: &'static str,
    id: &'static str,
    max_effort: &'static str,
    display_tier: ModelTier,
) -> crate::agents::definition::DefinitionModel {
    crate::agents::definition::DefinitionModel {
        name,
        id,
        effort: Some("high"),
        max_effort: Some(max_effort),
        takes_effort: true,
        display_tier: Some(display_tier),
    }
}

const fn orchestrator(id: &'static str) -> crate::agents::definition::DefinitionModel {
    crate::agents::definition::DefinitionModel {
        name: id,
        id,
        effort: None,
        max_effort: None,
        takes_effort: false,
        display_tier: None,
    }
}

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct AntigravityAdapter;

impl crate::agents::capabilities::CoreCapability for AntigravityAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &ANTIGRAVITY_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        let mut classification: Vec<_> = ANTIGRAVITY_HOOKS
            .iter()
            .map(|entry| super::hook_types::classification_sample(&entry.hook))
            .collect();
        for (event, payload) in [
            (
                "PreInvocation",
                r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl","invocationNum":0,"lastUserInput":"/compact"}"#,
            ),
            (
                "Stop",
                r#"{"conversationId":"11111111-1111-4111-8111-111111111111","workspacePaths":["/workspace/project"],"transcriptPath":"/tmp/transcript_full.jsonl","fullyIdle":true,"terminationReason":"TERMINAL_CUSTOM_HOOK","lastUserInput":"/compact"}"#,
            ),
        ] {
            classification.push(super::ClassificationSample::new(
                event,
                serde_json::from_str(payload).expect("valid compaction sample"),
                AgentHookClass::Lifecycle,
                None,
            ));
        }
        classification.push(super::ClassificationSample::new(
            PROVIDER_PERMISSION_ASK_EVENT,
            serde_json::json!({
                "conversation_id": "11111111-1111-4111-8111-111111111111",
                "agent_state": "tool_use",
                "cycle_mode": "auto",
                "tool_confirmation_pending": true,
            }),
            AgentHookClass::AwaitingUser,
            Some(AskKind::Permission),
        ));
        classification.push(super::ClassificationSample::new(
            PROVIDER_PERMISSION_ASK_EVENT,
            serde_json::json!({
                "conversation_id": "11111111-1111-4111-8111-111111111111",
                "agent_state": "working",
                "cycle_mode": "auto",
            }),
            AgentHookClass::Lifecycle,
            None,
        ));
        super::AdapterConformance {
            classification,
            spend: Some(super::SpendFixture {
                session_id: "11111111-1111-4111-8111-111111111111",
                file_name: "brain/11111111-1111-4111-8111-111111111111/.system_generated/logs/transcript_full.jsonl",
                body: super::SpendFixtureBody::Jsonl(
                    r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-07-13T23:23:09Z","model":"gemini-3-flash-preview","input_tokens":100,"cache_read_tokens":40,"output_tokens":20}"#,
                ),
            }),
            context_model: vec![
                super::ContextModelFixture {
                    effort: "xhigh",
                    producer: super::ContextModelProducer::Push {
                        source: "antigravity",
                        payload: serde_json::json!({
                            "conversation_id": "11111111-1111-4111-8111-111111111111",
                            "model": {
                                "id": "Gemini 4 Hydrogen (XHigh)",
                                "display_name": "Gemini 4 Hydrogen (XHigh)"
                            }
                        }),
                    },
                },
                super::ContextModelFixture {
                    effort: "xhigh",
                    producer: super::ContextModelProducer::Hook {
                        event_name: "PreInvocation",
                        payload: serde_json::json!({
                            "conversationId": "11111111-1111-4111-8111-111111111111",
                            "workspacePaths": ["/workspace/project"],
                            "invocationNum": 0,
                            "modelName": "gemini-4-hydrogen-xhigh"
                        }),
                    },
                },
                super::ContextModelFixture {
                    effort: "xhigh",
                    producer: super::ContextModelProducer::Local {
                        agent_id: "11111111-1111-4111-8111-111111111111",
                        files: vec![(
                            ".gemini/antigravity-cli/brain/11111111-1111-4111-8111-111111111111/.system_generated/logs/transcript_full.jsonl",
                            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-02T17:50:02Z","model":"gemini-4-hydrogen-xhigh","input_tokens":10636,"cache_read_tokens":0,"output_tokens":21}"#,
                        )],
                        home_env: &["HOME"],
                    },
                },
            ],
            local_session: Some(session::fixture_observation()),
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::HookCapability for AntigravityAdapter {
    fn waits_for_hook_reply(&self, _event_name: &str) -> bool {
        true
    }

    fn answer_actions(&self) -> AnswerActions {
        ANSWER_ACTIONS
    }

    fn tool_call_resolved(
        &self,
        _payload: &Value,
        native_key: &str,
        login_env: &BTreeMap<String, String>,
    ) -> bool {
        session::tool_call_resolved(native_key, login_env)
    }

    fn payload_hook_reply(&self, event_name: &str, _payload: &Value) -> super::HookReply {
        match event_name {
            "Stop" => super::HookReply::Json(serde_json::json!({ "decision": "" })),
            event if ANTIGRAVITY_EVENT_NAMES.contains(&event) => {
                super::HookReply::Json(serde_json::json!({}))
            }
            _ => super::HookReply::Silent,
        }
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let mut decoded = decode_catalog_hook(
            ANTIGRAVITY_HOOKS.iter().map(|entry| &entry.hook),
            event_name,
            None,
        );
        if event_name == PROVIDER_REST_EVENT {
            if let Some(statusline) = statusline::StatuslinePayload::from_value(payload)
                && let Some(agent_id) = statusline.conversation_id()
            {
                decoded.set_routing(HookRouting::session(Some(agent_id.into())));
                if let Some(rest) = statusline.provider_rest() {
                    decoded.set_provider_rest(rest);
                }
            }
            return Ok(decoded);
        }
        if event_name == PROVIDER_PERMISSION_ASK_EVENT {
            if let Some(statusline) = statusline::StatuslinePayload::from_value(payload)
                && let Some(agent_id) = statusline.conversation_id()
            {
                let (class, ask_kind, signal) = if statusline.root_permission_ask_pending() {
                    (
                        AgentHookClass::AwaitingUser,
                        Some(AskKind::Permission),
                        LifecycleSignal::AwaitingInput {
                            kind: AskKind::Permission,
                            ask_id: None,
                            detail: None,
                            extra_questions: 0,
                            native_key: session::pending_permission_ask_key(&agent_id, login_env),
                            granted_mode: statusline.permission_granted_mode(),
                            permission_tool: None,
                            plan_excerpt: None,
                        },
                    )
                } else {
                    (
                        AgentHookClass::Lifecycle,
                        None,
                        LifecycleSignal::AskResolved { native_key: None },
                    )
                };
                let mut output = HookOutput::new(ClassifiedHook {
                    class,
                    ask_kind,
                    event_name: event_name.to_owned(),
                });
                output.set_routing(HookRouting::session(Some(agent_id.as_str().into())));
                output.attach_lifecycle(AgentLifecycleObservation::new(
                    Some(agent_id.into()),
                    signal,
                ));
                return Ok(output);
            }
            return Ok(decoded);
        }
        let payload = &*session::payload_on_host(payload, login_env);
        let home = session::login_home(login_env);
        decoded.set_reply(self.payload_hook_reply(event_name, payload));
        let mut fields = decode_lifecycle_fields(event_name, payload, |path, id, read| {
            home.as_deref().map_or(PromptEvidence::Unread, |home| {
                session::read_prompt_under(home, path, id, read)
            })
        });
        decoded.set_routing(
            HookRouting::session(fields.agent_id.map(Into::into))
                .with_worktree(fields.worktree_path),
        );
        if fields.opens_native_subagent {
            decoded.set_native_subagent_opener();
        }
        if let Some(observation) = fields.lifecycle.as_mut()
            && matches!(observation.signal, LifecycleSignal::TurnEnded { .. })
            && let (Some(home), Some(path), Some(id)) = (
                home.as_deref(),
                observation.transcript_path.as_deref(),
                observation.agent_id.as_ref(),
            )
        {
            let path = Path::new(path);
            if matches!(
                observation.signal,
                LifecycleSignal::TurnEnded { errored: false, .. }
            ) {
                decoded.set_final_message(session::last_assistant_message_under(
                    home,
                    path,
                    id.as_str(),
                ));
            }
            if observation.background_shells.is_none() {
                observation.background_shells = session::running_background_shells_under(
                    home,
                    path,
                    id.as_str(),
                    Timestamp::now(),
                )
                .map(|shells| BackgroundShellReport::Snapshot { shells });
            }
        }
        decoded.set_turn_error(fields.turn_error);
        if let Some(observation) = fields.lifecycle {
            decoded.attach_lifecycle(observation);
        }
        Ok(decoded)
    }

    fn correlate_subagent(
        &self,
        input: SubagentCorrelationInput<'_>,
    ) -> Option<SubagentCorrelation> {
        session::correlate_subagent(input)
    }

    fn spawned_subagents(&self, input: SubagentSpawnInput<'_>) -> Vec<SpawnedSubagent> {
        session::spawned_subagents(input)
    }
}

impl crate::agents::capabilities::InstallationCapability for AntigravityAdapter {
    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&install::MANAGED_INTEGRATION)
    }

    fn folder_trust(
        &self,
        cwd: &Path,
        repo_root: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<crate::agents::FolderTrust> {
        Some(folder_trust::folder_trust(cwd, repo_root, login_env))
    }
}

impl crate::agents::capabilities::LaunchCapability for AntigravityAdapter {
    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn append_system_text_channel(&self) -> Option<SystemTextChannel> {
        Some(SystemTextChannel::AgentFile)
    }

    fn resolve_model_alias(&self, request: ModelAliasRequest<'_>) -> Option<ModelAliasResolution> {
        if !self.is_model_alias(request.alias) {
            return None;
        }
        let entry = MODELS.iter().find(|entry| entry.name == request.alias)?;
        Some(ModelAliasResolution {
            id: entry.id.to_owned(),
            rung: ModelAliasRung::Baked,
            warnings: Vec::new(),
            movement: None,
            refresh_failure: None,
        })
    }

    fn agent_file(
        &self,
        input: &crate::agents::AgentFileInput<'_>,
    ) -> Option<std::result::Result<crate::agents::AgentFile, crate::agents::AgentFileRefusal>>
    {
        Some(agent_file::plan(input))
    }

    fn agent_file_maintenance(
        &self,
        env: &BTreeMap<String, String>,
    ) -> Option<crate::agents::AgentFileMaintenance> {
        let plugin = install::launch_plugin_dir(env).ok()?;
        Some(agent_file::maintenance(&plugin))
    }

    fn shared_login_home_env_key(&self) -> Option<&'static str> {
        Some(session::LOGIN_HOME_ENV)
    }

    fn mounted_login_files(&self) -> &'static [MountedLoginFile] {
        &MOUNTED_LOGIN_FILES
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        session::login_home(env)
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &[session::HOME_ENV]
    }

    fn mounted_home_target(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        session::view_home(env)
    }

    fn added_dirs(&self) -> AddedDirs {
        AddedDirs::Workspace
    }

    fn configure_launch_args(
        &self,
        request: &crate::agents::capabilities::LaunchArgsRequest<'_>,
        extra_args: &mut Vec<String>,
    ) {
        if request.permission_roots.is_some()
            && request.isolation == crate::config::Isolation::Sandbox
            && !extra_args.iter().any(|arg| arg == SANDBOX_FLAG)
        {
            extra_args.push(SANDBOX_FLAG.to_owned());
        }
        if !request.added_dirs.is_empty() {
            let present: Vec<String> =
                crate::agents::PresetArgMatcher::Flag(vec![ADD_DIR_FLAG.to_owned()])
                    .occurrences(extra_args)
                    .into_iter()
                    .map(|entry| entry.value)
                    .collect();
            for dir in request
                .added_dirs
                .iter()
                .filter(|dir| !present.contains(dir))
            {
                extra_args.extend([ADD_DIR_FLAG.to_owned(), dir.clone()]);
            }
        }
    }

    fn configure_launch_settings(
        &self,
        request: &crate::agents::capabilities::LaunchSettingsRequest<'_>,
        paths: (&Path, &Path),
        extra_args: &mut Vec<String>,
        artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<(), crate::agents::skills::LaunchSettingsErr> {
        permissions::configure_launch_settings(request, paths, extra_args, artifact)
    }

    fn has_native_sandbox(&self) -> bool {
        true
    }

    fn native_sandbox_overridden(&self, argv: &[String]) -> bool {
        argv.iter().any(|arg| arg == SKIP_PERMISSIONS_FLAG)
    }

    fn takes_mcp_servers(&self) -> bool {
        true
    }

    fn mcp_server_args(
        &self,
        launch: &crate::agents::capabilities::McpLaunch<'_>,
        paths: (&Path, &Path),
        extra_args: &mut Vec<String>,
        artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<
        (Vec<String>, Vec<crate::agents::capabilities::UnappliedMark>),
        crate::agents::skills::LaunchSettingsErr,
    > {
        if launch.server.as_ref().is_some_and(|server| server.grant) {
            permissions::allow_mcp_server(paths, extra_args, artifact)?;
        }
        Ok((Vec::new(), Vec::new()))
    }

    fn serves_mcp_from_launch_env(&self) -> bool {
        true
    }

    fn mcp_server_name(&self) -> &'static str {
        MCP_SERVER_NAME
    }

    fn skills_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        session::env_path(env, "HOME").map(|home| home.join(".gemini/config/skills"))
    }

    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::Frontmatter
    }

    fn probe_version(&self) -> Option<String> {
        None
    }

    fn resumes_session(&self, session_id: &str) -> bool {
        session::valid_conversation_id(session_id)
    }

    fn resume_command(&self, session_id: &str, _cwd: &Path) -> Option<Vec<String>> {
        session::valid_conversation_id(session_id).then(|| {
            vec![
                "agy".to_owned(),
                "--conversation".to_owned(),
                session_id.to_owned(),
            ]
        })
    }
}

impl crate::agents::capabilities::SessionCapability for AntigravityAdapter {
    fn discover_local_sessions(
        &self,
        workspaces: &[&Path],
        login_env: &BTreeMap<String, String>,
    ) -> Vec<LocalSessionObservation> {
        session::discover(workspaces, login_env)
    }

    fn discover_pane_sessions(
        &self,
        demand: &[crate::agents::session::PaneSessionDemand],
        login_env: &BTreeMap<String, String>,
        _now: Timestamp,
    ) -> Option<Vec<LocalSessionObservation>> {
        Some(session::discover_panes(demand, login_env))
    }

    fn resumed_session_id_from_cmdline(&self, cmdline: &str) -> Option<crate::ids::AgentSessionId> {
        session::resumed_session_id(cmdline)
    }
}

impl crate::agents::capabilities::TranscriptCapability for AntigravityAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        session::messages(lines)
    }
}

impl crate::agents::capabilities::ContextCapability for AntigravityAdapter {
    fn prompt_cache_ttl(
        &self,
        _sign_in: Option<crate::agents::context::SignIn>,
    ) -> Option<crate::agents::context::PromptCacheLifetime> {
        Some(crate::agents::context::PromptCacheLifetime::Off)
    }

    fn observe_context(&self, source: &str, payload: &Value) -> Option<super::ContextObservation> {
        let parsed = statusline::StatuslinePayload::from_value(payload)?;
        let agent_id = parsed.conversation_id()?;
        let at_rest = parsed.at_rest();
        let permission_pending = parsed.root_permission_ask_pending();
        let (permission_mode_observed, _) = parsed.live_mode_observation();
        let mut observation = super::ContextObservation::new(
            agent_id,
            parsed.into_context(source, crate::agents::account::probe_now()),
        )?;
        observation.provider_at_rest = at_rest;
        observation.provider_permission_pending = Some(permission_pending);
        observation.permission_mode_observed = permission_mode_observed;
        Some(observation)
    }

    fn local_context_refresh(
        &self,
        _trigger: super::RefreshTrigger<'_>,
        ctx: &super::LocalContextRefreshCtx<'_>,
    ) -> Option<super::LocalContextRefresh> {
        let is_source = |path: &Path| {
            path.file_name()
                .is_some_and(|name| name == session::FULL_TRANSCRIPT)
        };
        let hint = ctx
            .current_transcript_path
            .or(ctx.prior_transcript_path)
            .map(Path::new)
            .filter(|path| is_source(path));
        let path = crate::agents::capabilities::SpendingCapability::session_transcript(
            self,
            ctx.agent_id,
            hint,
            ctx.login_env,
        )
        .filter(|path| is_source(path))?;
        spend::refresh(&path, ctx)
    }
}

impl crate::agents::capabilities::AccountCapability for AntigravityAdapter {
    fn probe_account(&self, login_env: &BTreeMap<String, String>) -> super::account::AccountProbe {
        let credential_home = session::credential_home(login_env);
        usage::read(credential_home.clone(), login_env).account(credential_home.as_deref())
    }

    fn foreign_login(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        let mount = session::account_mount(login_env)?;
        if usage::holds_credential(mount.account()) {
            return None;
        }
        usage::read(session::credential_home(login_env), login_env)
            .launch_refusal()
            .map(str::to_owned)
    }

    fn probe_account_usage(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> super::AccountUsageProbe {
        usage::read(session::credential_home(login_env), login_env).usage()
    }
}

impl crate::agents::capabilities::SpendingCapability for AntigravityAdapter {
    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        self.config_home(login_env)
            .map(|home| spend::sources(&home))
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

    fn session_transcript(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        let home = session::login_home(login_env)?;
        if let Some(path) =
            prior_path.filter(|path| session::valid_transcript_under(&home, path, session_id))
        {
            return Some(path.to_path_buf());
        }
        session::transcript_for_session_under(&home, session_id)
    }
}

fn mcp_allow_rule() -> String {
    format!("mcp({MCP_SERVER_NAME}/*)")
}

const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
const PRESET_EFFORT_LEVELS: &[&str] = EFFORT_LEVELS.split_at(4).0;

fn split_model_effort(model: &str) -> (&str, Option<&'static str>) {
    EFFORT_LEVELS
        .iter()
        .find_map(|effort| {
            let base = model.strip_suffix(effort)?.strip_suffix('-')?;
            (!base.is_empty()).then_some((base, Some(*effort)))
        })
        .unwrap_or((model, None))
}

#[derive(Default)]
struct DecodedLifecycleFields {
    agent_id: Option<String>,
    worktree_path: Option<String>,
    lifecycle: Option<AgentLifecycleObservation>,
    turn_error: Option<AgentTurnError>,
    opens_native_subagent: bool,
}

fn antigravity_turn_error(
    message: &str,
    quota: Option<&payloads::QuotaStop>,
) -> Option<AgentTurnError> {
    let verdict = quota
        .map(|_| TurnErrorClass::PausedRateLimit)
        .or_else(|| status_verdict(message));
    let message = crate::agents::context::cap_turn_error_label(message)?;
    let label = quota
        .and_then(|quota| quota.label.as_deref())
        .and_then(crate::agents::context::cap_turn_error_label)
        .unwrap_or(message);
    let at = Timestamp::now();
    let refill_at = quota
        .and_then(|quota| quota.refill_in_secs)
        .and_then(|secs| i64::try_from(secs).ok())
        .and_then(|secs| at.checked_add(jiff::SignedDuration::from_secs(secs)).ok());
    Some(AgentTurnError {
        refill_at,
        ..AgentTurnError::classified(at, Some(label), verdict)
    })
}

const OVERLOAD_STATUSES: [&str; 6] = [
    "Unavailable",
    "Internal",
    "DeadlineExceeded",
    "UNAVAILABLE",
    "INTERNAL",
    "DEADLINE_EXCEEDED",
];

const GENERIC_NOT_FOUND_MESSAGE: &str = "Requested entity was not found.";

fn status_verdict(error: &str) -> Option<TurnErrorClass> {
    const TRANSPORT: &str = "transport error (";
    const GRPC_CODE: &str = " (code ";
    let enclosed = |marker: &'static str| {
        error.match_indices(marker).filter_map(move |(at, _)| {
            let (inside, after) = error[at + marker.len()..].split_once(')')?;
            Some((&error[..at], inside, after))
        })
    };
    let code = |digits: &str| {
        (digits.len() == 3 && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| digits.parse::<u16>().ok())
            .flatten()
    };
    fn status_before(before: &str) -> Option<&str> {
        let rest = before.trim_end_matches(|ch: char| ch.is_ascii_uppercase() || ch == '_');
        let status = &before[rest.len()..];
        (status.bytes().any(|byte| byte.is_ascii_uppercase())
            && !rest.ends_with(|ch: char| ch.is_ascii_alphanumeric()))
        .then_some(status)
    }
    fn is_unknown_model_key(text: &str) -> bool {
        const PREFIX: &str = "unknown model key";
        const SUFFIX: &str = ": model not found";
        text.match_indices(PREFIX).any(|(at, _)| {
            let before = &text[..at];
            if before.ends_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_') {
                return false;
            }
            let rest = &text[at + PREFIX.len()..];
            if !rest.starts_with(|ch: char| ch.is_ascii_whitespace()) {
                return false;
            }
            let Some((key, after_suffix)) = rest.split_once(SUFFIX) else {
                return false;
            };
            let key = key.trim_start_matches(|ch: char| ch.is_ascii_whitespace());
            !key.is_empty()
                && !key.bytes().any(|b| b.is_ascii_whitespace() || b == b':')
                && (after_suffix.trim().is_empty()
                    || after_suffix.starts_with(": ")
                    || after_suffix.starts_with('\n')
                    || after_suffix.starts_with("\r\n"))
        })
    }
    let is_transient_not_found = |name: Option<&str>, after: &str| {
        matches!(name, Some("NotFound" | "NOT_FOUND"))
            && after.strip_prefix(": ").is_some_and(|message| {
                message
                    .strip_prefix(GENERIC_NOT_FOUND_MESSAGE)
                    .is_some_and(|rest| rest.trim().is_empty() || rest.starts_with(": "))
                    || is_unknown_model_key(message)
            })
    };
    let http_codes = enclosed(TRANSPORT).filter_map(|(_, status, after)| {
        let (name, digits) = status
            .rsplit_once(", HTTP ")
            .map(|(name, digits)| (Some(name), digits))
            .or_else(|| status.strip_prefix("HTTP ").map(|digits| (None, digits)))?;
        Some((name, code(digits)?, after))
    });
    let grpc_codes = enclosed(GRPC_CODE).filter_map(|(before, digits, after)| {
        let name = status_before(before)?;
        Some((Some(name), code(digits)?, after))
    });
    if let Some((name, code, after)) = http_codes.chain(grpc_codes).next() {
        return Some(match code {
            429 => TurnErrorClass::PausedRateLimit,
            500..=599 => TurnErrorClass::PausedOverloaded,
            404 if is_transient_not_found(name, after) => TurnErrorClass::PausedOverloaded,
            _ => TurnErrorClass::Failed,
        });
    }
    (enclosed(TRANSPORT).any(|(_, status, _)| OVERLOAD_STATUSES.contains(&status))
        || is_unknown_model_key(error))
    .then_some(TurnErrorClass::PausedOverloaded)
}

#[derive(Default)]
struct EventFacts {
    common: payloads::CommonPayload,
    signal: Option<LifecycleSignal>,
    prompt_read: Option<PromptRead>,
    background_shells: Option<BackgroundShellReport>,
    turn_error: Option<AgentTurnError>,
    subagent_outcome: Option<crate::agents::SubagentOutcome>,
    opens_native_subagent: bool,
}

fn decode_event_facts(event_name: &str, payload: &Value) -> Option<EventFacts> {
    match event_name {
        "PreInvocation" => {
            let invocation = payloads::parse::<payloads::InvocationPayload>(payload)?;
            let mut facts = EventFacts {
                opens_native_subagent: invocation.opens_native_subagent(),
                common: invocation.common,
                ..EventFacts::default()
            };
            if invocation.invocation_num == Some(0) {
                if let Some(bound) = invocation.initial_num_steps {
                    facts.prompt_read = Some(PromptRead::OpenedBelow(bound));
                    facts.signal = Some(LifecycleSignal::TurnStarted { turn_id: None });
                } else if facts.common.runs_compact_command() {
                    facts.signal = Some(LifecycleSignal::Compacting);
                } else {
                    facts.prompt_read = Some(PromptRead::Newest);
                    facts.signal = Some(LifecycleSignal::TurnStarted { turn_id: None });
                }
            }
            Some(facts)
        }
        "PostInvocation" => {
            let invocation = payloads::parse::<payloads::InvocationPayload>(payload)?;
            let prompt_read = invocation.initial_num_steps.map(PromptRead::TakenInFrom);
            Some(EventFacts {
                common: invocation.common,
                signal: prompt_read.map(|_| LifecycleSignal::TurnStarted { turn_id: None }),
                prompt_read,
                ..EventFacts::default()
            })
        }
        "PostToolUse:edit" | "PostToolUse:mutating" | "PostToolUse:observed" => {
            let tool = payloads::parse::<payloads::PostToolPayload>(payload)?;
            let failed = tool.failed();
            let effect = match event_name {
                "PostToolUse:edit" if !failed => ToolEffect::Editing,
                "PostToolUse:mutating" if !failed => ToolEffect::Mutating,
                _ => ToolEffect::Observed,
            };
            let name = tool.tool_name();
            let conversation_id = tool.common.conversation_id().and_then(non_empty_trimmed);
            let native_key = conversation_id
                .as_deref()
                .zip(tool.step_idx)
                .map(|(id, step)| session::permission_ask_key(id, step));
            let background_shells = conversation_id
                .as_deref()
                .and_then(|id| tool.finished_task_id(id))
                .map(|id| BackgroundShellReport::Finished { ids: vec![id] });
            Some(EventFacts {
                common: tool.common,
                signal: Some(LifecycleSignal::ToolUsed {
                    effect,
                    name,
                    native_key,
                    turn_id: None,
                }),
                background_shells,
                ..EventFacts::default()
            })
        }
        "Stop" => {
            let stop = payloads::parse::<payloads::StopPayload>(payload)?;
            let failed = stop.failed();
            let mut facts = EventFacts::default();
            facts.signal = if stop.closes_compaction() {
                Some(LifecycleSignal::CompactionEnded {
                    auto: Some(false),
                    failed,
                    echo: false,
                })
            } else {
                if stop.fully_idle == Some(true) {
                    facts.background_shells =
                        Some(BackgroundShellReport::Snapshot { shells: Vec::new() });
                }
                if failed {
                    let quota = stop.quota_stop();
                    facts.turn_error = stop
                        .error_message()
                        .and_then(|message| antigravity_turn_error(message, quota.as_ref()));
                    facts.subagent_outcome = Some(crate::agents::SubagentOutcome::Failed);
                    Some(LifecycleSignal::TurnEnded {
                        errored: true,
                        parked_on_background: false,
                        turn_id: None,
                    })
                } else {
                    if stop.fully_idle == Some(true) {
                        facts.subagent_outcome = if stop.user_canceled() {
                            Some(crate::agents::SubagentOutcome::Cancelled)
                        } else if stop.succeeded() {
                            Some(crate::agents::SubagentOutcome::Succeeded)
                        } else {
                            None
                        };
                    }
                    stop.fully_idle
                        .map(|fully_idle| LifecycleSignal::TurnEnded {
                            errored: false,
                            parked_on_background: !fully_idle,
                            turn_id: None,
                        })
                }
            };
            facts.common = stop.common;
            Some(facts)
        }
        _ => Some(EventFacts {
            common: payloads::parse::<payloads::CommonPayload>(payload)?,
            ..EventFacts::default()
        }),
    }
}

fn decode_lifecycle_fields(
    event_name: &str,
    payload: &Value,
    prompt_reader: impl FnOnce(&Path, &str, PromptRead) -> PromptEvidence,
) -> DecodedLifecycleFields {
    let Some(facts) = decode_event_facts(event_name, payload) else {
        return DecodedLifecycleFields::default();
    };
    let mut fields = DecodedLifecycleFields {
        opens_native_subagent: facts.opens_native_subagent,
        ..DecodedLifecycleFields::default()
    };
    let Some(agent_id) = facts.common.conversation_id().and_then(non_empty_trimmed) else {
        return fields;
    };
    let runs_compact = facts.common.runs_compact_command();
    fields.worktree_path = facts
        .common
        .workspace_paths
        .into_iter()
        .find(|path| !path.trim().is_empty());
    let Some(signal) = facts.signal else {
        fields.agent_id = Some(agent_id);
        return fields;
    };
    let transcript_path = facts
        .common
        .transcript_path
        .filter(|path| !path.trim().is_empty());
    let evidence = match (facts.prompt_read, transcript_path.as_deref()) {
        (Some(read), Some(path)) => prompt_reader(Path::new(path), agent_id.as_str(), read),
        _ => PromptEvidence::Unread,
    };
    let mut snapshot = matches!(facts.prompt_read, Some(PromptRead::TakenInFrom(_)));
    let (signal, prompt) = match evidence {
        PromptEvidence::Prompt(prompt) => (signal, Some(prompt)),
        PromptEvidence::QueuedBehindCompact(prompt) => {
            snapshot = false;
            (signal, Some(prompt))
        }
        PromptEvidence::Compact => (LifecycleSignal::Compacting, None),
        PromptEvidence::CompactionEnded { prompt } => {
            snapshot = false;
            (
                LifecycleSignal::CompactionEnded {
                    auto: Some(true),
                    failed: false,
                    echo: false,
                },
                prompt,
            )
        }
        PromptEvidence::Unread if !snapshot => {
            let signal =
                if matches!(facts.prompt_read, Some(PromptRead::OpenedBelow(_))) && runs_compact {
                    LifecycleSignal::Compacting
                } else {
                    signal
                };
            (signal, None)
        }
        PromptEvidence::Unread | PromptEvidence::NoPrompt => {
            fields.agent_id = Some(agent_id);
            return fields;
        }
    };
    let mut observation = AgentLifecycleObservation::new(Some(agent_id.as_str().into()), signal);
    observation.worktree_path = fields.worktree_path.clone();
    observation.prompt = SanitizedPrompt::new(prompt.as_deref());
    observation.transcript_path = transcript_path;
    observation.state_snapshot = snapshot.then_some(true);
    observation.background_shells = facts.background_shells;
    observation.subagent_outcome = facts.subagent_outcome;
    if let Some(model) = facts.common.model_name.as_deref().map(str::trim)
        && !model.is_empty()
    {
        let (base, effort) = split_model_effort(model);
        observation.launch.model = Some(base.to_owned());
        observation.launch.effort = effort.map(ToOwned::to_owned);
    }
    fields.agent_id = Some(agent_id);
    fields.lifecycle = Some(observation);
    fields.turn_error = facts.turn_error;
    fields
}

#[cfg(test)]
fn post_tool_event(tool: &str) -> Option<&'static str> {
    ANTIGRAVITY_HOOKS
        .iter()
        .filter(|hook| hook.config_event == "PostToolUse")
        .find(|hook| {
            let names = hook.config_matcher.unwrap();
            let names = names.strip_prefix('^').unwrap().strip_suffix('$').unwrap();
            let names = names
                .strip_prefix('(')
                .and_then(|names| names.strip_suffix(')'))
                .unwrap_or(names);
            names.split('|').any(|name| match name.strip_suffix(".*") {
                Some(prefix) => tool.starts_with(prefix),
                None => tool == name,
            })
        })
        .map(|hook| hook.hook.event)
}

#[cfg(test)]
pub(in crate::agents) fn catalog_event_for_capture(
    native_event: &str,
    payload: &Value,
) -> &'static str {
    if native_event == "PostToolUse" {
        let tool = payload
            .get("toolCall")
            .and_then(|call| call.get("name"))
            .and_then(Value::as_str);
        return tool.and_then(post_tool_event).unwrap_or_else(|| {
            panic!("captured PostToolUse (tool {tool:?}) matches no installed Antigravity hook")
        });
    }
    ANTIGRAVITY_HOOKS
        .iter()
        .find(|entry| entry.config_event == native_event && entry.config_matcher.is_none())
        .map(|entry| entry.hook.event)
        .unwrap_or_else(|| {
            panic!("captured event {native_event:?} matches no installed Antigravity hook")
        })
}

#[cfg(test)]
fn observe_lifecycle_with_prompt_reader(
    event_name: &str,
    payload: &Value,
    prompt_reader: impl FnOnce(&Path, &str, Option<u64>) -> Option<String>,
) -> Option<AgentLifecycleObservation> {
    decode_lifecycle_fields(event_name, payload, |path, session_id, read| {
        let taken_in_from = match read {
            PromptRead::TakenInFrom(step) => Some(step),
            PromptRead::Newest | PromptRead::OpenedBelow(_) => None,
        };
        prompt_reader(path, session_id, taken_in_from).into()
    })
    .lifecycle
}
