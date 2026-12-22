//! Pi hook adapter.
//!
//! Pi's integration surface is in-process TypeScript extensions, so the
//! adapter ships one — [`extension.ts`](./extension.ts), embedded at compile
//! time and installed whole-file under the login's `extensions/rimz.ts`. The
//! extension forwards pi's lifecycle events to `rimz hooks feed --source pi`
//! as fire-and-forget children, inverting the Claude/Codex child direction
//! (pi runs RimZ, not the other way around); the wire it posts is the typed
//! shape in [`payloads`], with the model, effort, fast reading, and context gauge
//! (`context_pct` / `context_window` / `total_tokens`) and cumulative cost
//! stamped on every envelope from the in-process extension — payload-first, so
//! the sidebar's bar and dollar line stay current with the turn-end spend walk
//! reconciling the final total. The extension also requests OpenAI priority
//! serving for fast launches, gated by the session's current model, and registers
//! RimZ's MCP server with the load modes this adapter computes into the launch env.
//! Lifecycle maps per docs/internals/agents/adapter_pi.md: `session_start`
//! registers, `before_agent_start` starts the turn with the prompt,
//! `agent_end` captures its in-band verdict, `agent_settled` ends it once no
//! automatic continuation remains,
//! `tool_execution_end` is the mutating-tool heartbeat and questionnaire
//! resolution boundary, and
//! `session_before_compact`/`session_compact`/`session_shutdown` are the
//! compaction and exit signals. Spend stays in [`spend`].
//!
//! Two wired events are asks. `tool_call`, pi's pre-tool gate, is awaited by
//! pi; the `@juicesharp/rpiv-ask-user-question` extension draws the
//! `ask_user_question` questionnaire in pi's pane, and RimZ records that one
//! blocking tool as a native question and returns neutral so pi can open its
//! UI. `ui_prompt_start` (Pi 0.84.4+) marks any other extension dialog opened
//! inside a run as a generic question, and `ui_prompt_end` clears it by key.
//! `tool_result`, also awaited, reads its reply for hook context (a supervised
//! run's deadline rung, the smart-compaction reminder) for the extension to
//! steer in.
//! Managed extension instances also identify child Pi sessions through
//! RimZ-owned process-lineage markers and feed lifecycle rows keyed by the
//! child's own session id, so its model, effort, context, and usage envelopes
//! enrich the nested row. Background tasks stay declared off.

mod account;
mod ask;
mod payloads;
mod spend;
mod transcript;

use crate::agents::capabilities::*;
use crate::agents::context::reading::{
    CallSplit, ChannelReadingShape, ContextReading, ContextReadingShape,
};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

use super::AskKind;
use super::context::{
    AgentContext, AgentCost, AgentRateLimits, AgentTokenUsage, AgentTurnError, cap_turn_error_label,
};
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
use super::observation::{AgentUsageSummary, payload_has_context_observation};
use super::pricing::PriceBook;
use super::{
    AgentLifecycleObservation, AnswerActions, HookOutput, HookRouting, Result, SanitizedPrompt,
    SubagentIdentity, TranscriptMessage, non_empty_trimmed, optional_payload_string,
    resolve_subagent_identity, sanitize_user_prompt,
};

/// Everything `const` about Pi, in one place. See [`AgentSpec`] for the
/// spec-vs-trait split.
static PI_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "pi",
    aliases: &[],
    display_name: "Pi",
    brand: Brand {
        emblem: None,
        color: 29,
        color_rgb: (0x27, 0xa0, 0x77),
    },
    // Pi sessions span whatever provider account the user wired, so no single
    // brand prefix is honest — the tier renders bare.
    plan_label: PlanLabel::TitleCaseOnly,
    plan_capacities: None,
    // Pi is the multi-provider client: it runs *on* other providers'
    // subscriptions rather than metering one of its own.
    sub_providers: &[],
    expected_windows: &[],
    // Pi's built-in tool set: `edit`/`write` edit files; the Unix `bash` and
    // optional Windows `powershell` tools mutate without editing, so the
    // reasoning phase survives them. The rpiv questionnaire extension
    // contributes the one blocking ask tool.
    tools: ToolClassification {
        input_key: None,
        mutating: &["bash", "edit", "write", "powershell"],
        editing: &["edit", "write"],
        blocking: &[("ask_user_question", AskKind::Question)],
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
        authoritative_account_spend: true,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Supplement,
        account_login_surface: true,
        // The extension steers the `tool_result` reply's `context` in as a
        // custom message, seen before the next model call.
        hook_context: Some(HookContextReply::TopLevel {
            event: "tool_result",
            key: "context",
        }),
        prompt_context: false,
        // Pi itself runs tools unasked; the rpiv questionnaire extension owns
        // a native blocking question UI on the same awaited `tool_call` gate.
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: false,
        context_lags_compaction: false,
        lifecycle_reports_fill: true,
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
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: true,
            permission_tool: false,
            plan_body: false,
            plan_approval_ask: false,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: false,
            session_end_reason: true,
            request_retry: false,
            native_child_lifecycle: true,
            native_child_outcome: true,
            native_child_cost: false,
            background_shells: false,
            background_scripts: false,
        },
    },
    coverage: PI_COVERAGE,
    user_coverage: PI_USER_COVERAGE,
    lifecycle_hooks: PI_LIFECYCLE_HOOKS,
    default_context_window: None,
    default_model: None,
    process_names: &["pi"],
    bin_names: &["pi"],
    bin_identity: None,
    extra_bin_dirs: &[],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        long_cache_env: Some(("PI_CACHE_RETENTION", "long")),
        picker: Some(&["pi", "--resume"]),
        definitions: DEFINITIONS,
        program: Some("pi"),
        fixed_args: &[],
        no_session_flags: &["--no-session"],
        prompt: super::PromptStyle::PositionalAfterDoubleDash,
        resume: Some(super::SessionCommand {
            before_id: &["pi", "--session"],
            after_id: &[],
        }),
        fork: Some(super::SessionCommand {
            before_id: &["pi", "--fork"],
            after_id: &[],
        }),
        restores_session_model: true,
        model_dependent_flags: &["--provider"],
        permission: super::LaunchPermissionArgs {
            default: Some(crate::agents::PermissionMode::Auto),
            mapped_modes: [crate::agents::PermissionMode::Yolo; 4],
            auto_approve: super::AutoApproveSupport::RunsAsYolo,
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Supported {
                tools: &["codemode"],
                without_tools: &["--tools", "+codemode"],
                // The installed extension replaces Pi's codemode with one in `only` mode.
                env: Some(("RIMZ_PI_CODEMODE_ONLY", "1")),
                // Settings `defaultTools`, MCP activation, and session restore can turn
                // it on with nothing on argv; an exclusion holds against all three.
                off_env: None,
                off_exclude: Some((&["--exclude-tools", "-xt"], "codemode")),
            },
            auto_compact: None,
            model: Some(super::StaticPresetMatcher::Flag(&["--model"])),
            effort: Some(super::StaticPresetMatcher::Flag(&["--thinking"])),
            system_prompt_file: Some(super::StaticPresetMatcher::TextFlag(&["--system-prompt"])),
            fast: super::FastSwitch::ExtensionEnv,
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: Some(super::DeliverRecipes {
            send_now: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Enter,
            )]),
            queue: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::AltEnter,
            )]),
            slash_command: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Enter,
            )]),
            interrupt: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Escape,
            )]),
        }),
        compact: Some(super::CompactRecipe {
            token: "/compact",
            guidance: super::CompactGuidance::Bare,
            continuation: super::CompactContinuation::SeparatePrompt,
            mid_turn: super::CompactMidTurn::InterruptThenCommand,
        }),
    },
};

const PI_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "session_start/before_agent_start/agent_settled",
    },
    permission: ConcernCoverage::Unsupported {
        reason: "pi runs tools unasked; extension permission dialogs raise only a generic wait",
    },
    plan_approval: ConcernCoverage::Unsupported {
        reason: "no plan-approval gate",
    },
    user_question: ConcernCoverage::Wired {
        via: "tool_call (ask_user_question, rpiv extension tool) + ui_prompt_start/ui_prompt_end (Pi 0.84.4+ extension dialogs)",
    },
    answer: ConcernCoverage::Wired {
        via: "plan_answer questionnaire choreography (ANSWER_ACTIONS in adapters/pi/ask.rs)",
    },
    compaction: ConcernCoverage::Wired {
        via: "session_before_compact/session_compact/session_compact_failed",
    },
    subagents: ConcernCoverage::Wired {
        via: "child pi sessions self-identify through RimZ process-lineage markers and feed lifecycle keyed by their own session id",
    },
    launch_reminders: ConcernCoverage::Wired {
        via: "extension before_agent_start systemPrompt",
    },
    background_parking: ConcernCoverage::Unsupported {
        reason: "no background-task parking",
    },
    background_shells: ConcernCoverage::Unsupported {
        reason: "background shells are not mapped",
    },
    session_end: ConcernCoverage::Wired {
        via: "session_shutdown",
    },
    // `agent_settled` is the native final-idle boundary, while the shared
    // coverage concern also asks for an idle-timeout Notification nudge.
    idle_notification: ConcernCoverage::Partial {
        via: "agent_settled + stall window",
        gap: "no idle-timeout Notification nudge",
    },
    context_usage: ConcernCoverage::Wired {
        via: "extension context usage (row gauge + AgentContext.tokens)",
    },
    realtime_cost: ConcernCoverage::Wired {
        via: "extension cumulative-cost push reconciled to authoritative session-transcript spend",
    },
    rich_context: ConcernCoverage::Wired {
        via: "extension envelopes on every value-changing event, including throttled streaming updates and resume hydration",
    },
    hook_install: ConcernCoverage::Wired {
        via: "~/.pi/agent/extensions/rimz.ts",
    },
    account_spend: ConcernCoverage::Wired {
        via: "auth.json/session spend + after_provider_response headers + OAuth usage probe",
    },
    tool_stats: ConcernCoverage::Wired {
        via: "tool_execution_end names + session toolCall blocks",
    },
    remote_control: ConcernCoverage::Unsupported {
        reason: "no remote-control surface",
    },
};

const PI_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "the card opens with the pi session, follows every turn, and clears at shutdown",
    },
    live: CapabilityLevel::Full {
        note: "pi pushes context fill, the token split, and the running dollar as they change",
    },
    history: CapabilityLevel::Full {
        note: "past sessions carry pi's complete tokens and dollars",
    },
    account: CapabilityLevel::Full {
        note: "login and plan with the backing provider's windows, their fill, reset, and credits",
    },
    ask: CapabilityLevel::Full {
        note: "questionnaires and extension dialogs raise Waiting; questionnaire choices reach rimz asks",
    },
    subagents: CapabilityLevel::Partial {
        shows: "child pi sessions nest under the parent, with label, context, tokens, and cost",
        limit: "pi-subagents foreground children appear only when they load the rimz extension",
    },
};

const PI_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
    registered: HookCoverage::Native {
        event: "session_start",
    },
    turn_started: HookCoverage::Native {
        event: "before_agent_start",
    },
    turn_ended: HookCoverage::Native {
        event: "agent_settled",
    },
    tool_used: HookCoverage::Native {
        event: "tool_execution_end",
    },
    awaiting_input: HookCoverage::Native { event: "tool_call" },
    subagent_started: HookCoverage::Native {
        event: "subagent_started",
    },
    subagent_stopped: HookCoverage::Native {
        event: "subagent_stopped",
    },
    compacting: HookCoverage::Native {
        event: "session_before_compact",
    },
    compaction_ended: HookCoverage::Native {
        event: "session_compact",
    },
    // Extension skips `/reload` shutdown: same session re-registers in place,
    // so every shutdown reaching RimZ is a real end.
    ended: HookCoverage::Native {
        event: "session_shutdown",
    },
    lost: HookCoverage::Derived {
        via: "rimz exec wrapper",
        gap: "native hooks do not report mux-session death",
    },
};

/// Everything the extension forwards to RimZ, in `pi.on(...)` registration
/// order. Accumulation-only subscriptions such as `session_tree` stay private.
const PI_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle( "session_start", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle( "before_agent_start", r#"{"session_id":"sess-1","prompt":"fix auth"}"#).progress(),
    HookEventSpec::lifecycle( "agent_end", r#"{"session_id":"sess-1","stop_reason":"stop"}"#).progress(),
    HookEventSpec::lifecycle( "agent_settled", r#"{"session_id":"sess-1","stop_reason":"stop"}"#),
    HookEventSpec::lifecycle( "turn_end", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle( "after_provider_response", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle( "message_update", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle( "session_info_changed", r#"{"session_id":"sess-1","session_name":"Parser cleanup"}"#),
    HookEventSpec::lifecycle( "tool_execution_end", r#"{"session_id":"sess-1","tool_call_id":"sibling-call","tool_name":"bash"}"#).progress(),
    HookEventSpec::lifecycle( "tool_result", r#"{"session_id":"sess-1","tool_call_id":"sibling-call","tool_name":"bash"}"#),
    HookEventSpec::blocking( "ui_prompt_start", r#"{"session_id":"sess-1","ui_prompt_id":"ui_prompt:1","ui_prompt_kind":"confirm","ui_prompt_title":"Allow rm -rf build?","has_ui":true}"#, AskKind::Question),
    HookEventSpec::lifecycle( "ui_prompt_end", r#"{"session_id":"sess-1","ui_prompt_id":"ui_prompt:1"}"#).progress(),
    HookEventSpec::lifecycle( "model_select", r#"{"session_id":"sess-1","model":"gpt-5.5"}"#),
    HookEventSpec::lifecycle( "thinking_level_select", r#"{"session_id":"sess-1","effort":"high"}"#),
    HookEventSpec::lifecycle( "session_before_compact", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle( "session_compact", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle( "session_compact_failed", r#"{"session_id":"sess-1","compaction_reason":"manual"}"#),
    HookEventSpec::lifecycle( "session_shutdown", r#"{"session_id":"sess-1"}"#).session_ended(),
    HookEventSpec::lifecycle( "subagent_started", r#"{"session_id":"sess-1","cwd":"/work/project","subagent_id":"run-1#0","subagent_label":"scout","subagent_source":"pi-session"}"#),
    HookEventSpec::lifecycle( "subagent_stopped", r#"{"session_id":"sess-1","cwd":"/work/project","subagent_id":"run-1#0","subagent_label":"scout","subagent_source":"pi-session","errored":true,"total_tokens":1200}"#),
    HookEventSpec::blocking( "tool_call", r#"{"session_id":"sess-1","tool_call_id":"ask-call","tool_name":"ask_user_question","tool_input":{"questions":[{"question":"Which route?","header":"Route","options":[{"label":"Safe","description":"Stage it"},{"label":"Fast","description":"Ship it"}]}]}}"#, AskKind::Question)
        .synchronous(),
];

/// The RimZ pi extension, embedded at compile time and written whole-file on
/// install. Carries [`super::managed_source::RIMZ_MANAGED_MARKER`] on its first
/// line.
const EXTENSION_SOURCE: &str = include_str!("extension.ts");

const PI_MANAGED_SOURCE: ManagedSource = ManagedSource::new(
    "pi",
    EXTENSION_SOURCE,
    PI_HOOKS,
    "extension",
    pi_extension_path,
);

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct PiAdapter;

const DEFINITIONS: crate::agents::definition::DefinitionSpec =
    crate::agents::definition::DefinitionSpec {
        variants: &[],
        runs_other_providers_models: true,
        home_series: None,
        line_names: &[],
        effort: Some("xhigh"),
        models: &[],
        prefixes: &[],
        foreign_prefixes: &[],
        tools: crate::agents::definition::DefinitionTools::Optional(render_definition_tools),
        prompt_appends: false,
    };

fn render_definition_tools(
    tools: &crate::agents::ToolSet,
    extra: &[&str],
) -> (Vec<String>, Vec<crate::agents::ToolNotice>) {
    use crate::agents::ToolNotice;

    let mut mapped = Vec::new();
    let mut dropped = Vec::new();
    let mut restrictions = tools.restrictions().to_vec();
    // Pi has no Skill tool: it lists skills in the system prompt only while `read` or `bash`
    // is enabled, and the model loads them with that tool.
    let skills_load = tools.has("Skill") && (tools.has("Read") || tools.has("Bash"));
    for name in tools.bases() {
        if (skills_load && name == "Skill") || extra.contains(&name.as_str()) {
            continue;
        }
        let Some(tool) = crate::agents::tools::PI_TOOL_NAMES
            .iter()
            .find_map(|&(canonical, native)| (name == canonical).then_some(native))
        else {
            dropped.push(name.clone());
            restrictions.retain(|base| base != name);
            continue;
        };
        if !mapped.contains(&tool) {
            mapped.push(tool);
        }
    }
    for &tool in extra {
        if !mapped.contains(&tool) {
            mapped.push(tool);
        }
    }
    let mut notices = Vec::new();
    if !dropped.is_empty() {
        notices.push(ToolNotice::Dropped(dropped));
    }
    if !restrictions.is_empty() {
        notices.push(ToolNotice::Restrictions(restrictions));
    }
    let mut argv = if mapped.is_empty() {
        vec!["--no-tools".to_owned()]
    } else {
        vec!["--tools".to_owned(), mapped.join(",")]
    };
    if !tools.has("Skill") {
        argv.push("--no-skills".to_owned());
    }
    (argv, notices)
}

impl crate::agents::capabilities::CoreCapability for PiAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &PI_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        let mut samples = super::hook_types::catalog_classification_corpus(PI_HOOKS);
        samples.push(super::ClassificationSample::new(
            "tool_execution_end",
            serde_json::json!({
                "session_id": "sess-1",
                "tool_call_id": "ask-call",
                "tool_name": "ask_user_question"
            }),
            super::AgentHookClass::Lifecycle,
            None,
        ));
        super::AdapterConformance {
            classification: samples,
            spend: Some(super::SpendFixture {
                session_id: "sess-1",
                file_name: "2026-06-02T10-00-00-000Z_sess-1.jsonl",
                body: super::SpendFixtureBody::Jsonl(concat!(
                    r#"{"type":"message","timestamp":"2026-06-02T10:00:00.000Z","message":{"role":"assistant","model":"gpt-5","usage":{"input":100,"output":50,"cost":{"total":0.42}}}}"#,
                    "\n",
                    r#"{"type":"message","timestamp":"2026-06-02T10:01:00.000Z","message":{"role":"toolResult","usage":{"output":10,"cost":{"total":0.08}}}}"#,
                    "\n",
                    r#"{"type":"compaction","timestamp":"2026-06-02T10:02:00.000Z","usage":{"output":20,"cost":{"total":0.12}}}"#,
                )),
            }),
            context_model: vec![
                super::ContextModelFixture {
                    effort: "high",
                    producer: super::ContextModelProducer::Push {
                        source: "pi",
                        payload: serde_json::json!({
                            "session_id": "sess-1",
                            "model": "gpt-5.5",
                            "provider": "openai-codex",
                            "effort": "high"
                        }),
                    },
                },
                super::ContextModelFixture {
                    effort: "high",
                    producer: super::ContextModelProducer::Hook {
                        event_name: "session_start",
                        payload: serde_json::json!({
                            "session_id": "sess-1",
                            "model": "gpt-5.5",
                            "effort": "high"
                        }),
                    },
                },
            ],
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::LaunchCapability for PiAdapter {
    fn inherit_model(
        &self,
        parent: &crate::agents::AgentState,
    ) -> std::result::Result<Option<String>, String> {
        let Some(model) = parent.current_model() else {
            return Ok(None);
        };
        let Some(provider) = parent
            .context
            .as_ref()
            .and_then(|ctx| ctx.model_provider.as_deref())
            .map(str::trim)
            .filter(|provider| !provider.is_empty())
        else {
            return Err(
                "`model: inherit` cannot map the pi parent's model without its selected provider; \
                 pass `model` at launch"
                    .to_owned(),
            );
        };
        Ok(Some(format!("{provider}/{model}")))
    }

    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn shared_home_entries(&self) -> &'static [SharedHomeEntry] {
        use crate::agents::capabilities::SharedHomeKind::{Dir, File};
        &[
            SharedHomeEntry {
                name: "settings.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "models.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "mcp.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "keybindings.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "trust.json",
                kind: File,
            },
            SharedHomeEntry {
                name: "AGENTS.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "CLAUDE.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "SYSTEM.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "APPEND_SYSTEM.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "extensions",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "skills",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "prompts",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "themes",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "npm",
                kind: Dir,
            },
            SharedHomeEntry {
                name: "git",
                kind: Dir,
            },
        ]
    }

    fn private_home_entries(&self) -> &'static [&'static str] {
        &[
            "auth.json",
            "models-store.json",
            "mcp-auth.json",
            "oauth.json",
            "mcp.log",
            "crashes.json",
            "pi-debug.log",
            "pi-tui-debug.log",
            "pi-tui-crash.log",
        ]
    }

    fn history_home_entries(&self) -> &'static [&'static str] {
        &["sessions"]
    }

    // Not `--append-system-prompt`: it replaces the user's discovered APPEND_SYSTEM.md.
    fn append_system_text_channel(&self) -> Option<crate::agents::capabilities::SystemTextChannel> {
        Some(crate::agents::capabilities::SystemTextChannel::ExtensionEnv)
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["PI_CODING_AGENT_DIR"]
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        spend::pi_config_dir_from(
            env.get("PI_CODING_AGENT_DIR").map(String::as_str),
            env.get("HOME").map(Path::new),
        )
    }

    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::Frontmatter
    }

    /// The installed extension registers RimZ's server from the launch env (`mcp_launch_env`),
    /// and `mcp_server_args` keeps Pi's MCP tools in RimZ's rendered `--tools` list. Pi cannot
    /// switch its own servers off per launch, so a list that limits them warns.
    fn takes_mcp_servers(&self) -> bool {
        true
    }

    fn serves_mcp_from_launch_env(&self) -> bool {
        true
    }

    /// `--no-mcp` connects no server, the one the extension registers included, and
    /// `--no-extensions` (`-ne`) loads neither `rimz.ts` nor Pi's built-in MCP extension.
    fn rimz_server_switched_off<'a>(&self, extra_args: &'a [String]) -> Option<(&'a str, &'a str)> {
        extra_args
            .iter()
            .find(|arg| matches!(arg.as_str(), "--no-mcp" | "--no-extensions" | "-ne"))
            .map(|flag| (flag.as_str(), ""))
    }

    /// An installed extension that differs from the shipped one may not read the launch env, and
    /// nothing refreshes it at launch.
    fn launch_env_server_stale(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        let path = PI_MANAGED_SOURCE
            .outdated_files(login_env)
            .into_iter()
            .next()?;
        Some(format!(
            "the installed Pi extension {} differs from the one this rimz ships, so this launch \
             reaches RimZ through its skills: run `rimz hooks install pi`",
            path.display()
        ))
    }

    fn mcp_launch_env(
        &self,
        served: Option<&[crate::mcp::launch_env::Served]>,
        server_mark: Option<crate::mcp::catalog::LoadMode>,
        code_mode: Option<bool>,
    ) -> Vec<(&'static str, Option<String>)> {
        vec![(
            ENV_MCP_EXPOSURE,
            served.map(|served| mcp_registration(served, server_mark, code_mode).to_string()),
        )]
    }

    fn mcp_tool_load(&self, env: &BTreeMap<String, String>, tool: &str) -> Option<&'static str> {
        let fields: Value = serde_json::from_str(env.get(ENV_MCP_EXPOSURE)?).ok()?;
        let exposure = fields["toolExposure"]
            .get(tool)
            .or_else(|| fields.get("exposure"))
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_EXPOSURE);
        ["direct", "codemode", "deferred", "hidden"]
            .into_iter()
            .find(|name| *name == exposure)
    }

    fn mcp_server_args(
        &self,
        launch: &crate::agents::capabilities::McpLaunch<'_>,
        _paths: (&Path, &Path),
        extra_args: &mut Vec<String>,
        _artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<
        (Vec<String>, Vec<crate::agents::capabilities::UnappliedMark>),
        crate::agents::skills::LaunchSettingsErr,
    > {
        let warnings = crate::config::mcps_limit(launch.mcps)
            .then(|| {
                "Pi cannot limit its own MCP servers per launch: the profile's mcps list applies \
                 to RimZ's capabilities only, and Pi loads every server it configures"
                    .to_owned()
            })
            .into_iter()
            .collect();
        let unapplied = launch.unapplied_marks(
            "Pi takes a load mode only for RimZ's server and its capabilities",
            None,
        );
        if launch.rendered_tools.is_some() && self.rimz_server_switched_off(extra_args).is_none() {
            let server_mark = crate::config::server_mark(launch.mcps);
            keep_mcp_tools(extra_args, launch.served, server_mark, launch.code_mode);
        }
        Ok((warnings, unapplied))
    }
}

/// The exposure fields of RimZ's server registration, as JSON, which the installed extension
/// passes to `registerMcpServer` unchanged.
const ENV_MCP_EXPOSURE: &str = "RIMZ_PI_MCP_EXPOSURE";

/// The exposure Pi gives an MCP tool its registration leaves unset.
const DEFAULT_EXPOSURE: &str = "codemode";

/// The exposure Pi gives each tool RimZ serves for `served`: `direct` for an `:always` mark,
/// `deferred` for a `:deferred` one, and for an unmarked tool the one `server_mark`, the mark
/// on `rimz`, gives the same way, else Pi's default `codemode`, except under `code-mode off`,
/// which excludes codemode, where it is `deferred`. A launch that serves nothing has none.
fn tool_exposures(
    served: &[crate::mcp::launch_env::Served],
    server_mark: Option<crate::mcp::catalog::LoadMode>,
    code_mode: Option<bool>,
) -> Vec<(&'static str, &'static str)> {
    use crate::mcp::catalog::LoadMode;
    let exposure = |mark| match mark {
        LoadMode::Always => "direct",
        LoadMode::Deferred => "deferred",
    };
    let unmarked = server_mark
        .map(exposure)
        .unwrap_or(if code_mode == Some(false) {
            "deferred"
        } else {
            DEFAULT_EXPOSURE
        });
    if served.is_empty() {
        return Vec::new();
    }
    let capabilities: Vec<_> = served.iter().map(|(capability, _)| *capability).collect();
    crate::mcp::catalog::tools_for(&capabilities)
        .map(|tool| {
            let mark = served
                .iter()
                .find(|(capability, _)| Some(*capability) == tool.capability)
                .and_then(|(_, mark)| *mark);
            (tool.name, mark.map_or(unmarked, exposure))
        })
        .collect()
}

/// The `exposure` and `toolExposure` fields of RimZ's server registration for `served`. Pi
/// counts the server-level `exposure` among the server's exposures whether a tool takes it or
/// not, and turns discovery tools on and words its prompt by them, so it is the exposure most
/// served tools take (a tie goes to `codemode`, then `direct`), left unset when it is Pi's
/// default, and `toolExposure` names only the tools that take another.
fn mcp_registration(
    served: &[crate::mcp::launch_env::Served],
    server_mark: Option<crate::mcp::catalog::LoadMode>,
    code_mode: Option<bool>,
) -> Value {
    let tools = tool_exposures(served, server_mark, code_mode);
    let takers = |exposure: &&str| tools.iter().filter(|(_, taken)| taken == exposure).count();
    // `max_by_key` keeps the last of equal counts, so the order runs from least preferred.
    let server = ["deferred", "direct", DEFAULT_EXPOSURE]
        .into_iter()
        .max_by_key(takers)
        .unwrap_or(DEFAULT_EXPOSURE);
    let mut fields = serde_json::Map::new();
    if server != DEFAULT_EXPOSURE {
        fields.insert("exposure".to_owned(), server.into());
    }
    let tools: serde_json::Map<String, Value> = tools
        .into_iter()
        .filter(|(_, exposure)| *exposure != server)
        .map(|(tool, exposure)| (tool.to_owned(), exposure.into()))
        .collect();
    if !tools.is_empty() {
        fields.insert("toolExposure".to_owned(), Value::Object(tools));
    }
    Value::Object(fields)
}

/// Adds to RimZ's rendered tools flag, the first `--tools` or `--no-tools` (a later `--tools` is
/// the user's own), what keeps Pi's MCP machinery as with no list. An `mcp__` entry makes the
/// list filter MCP tools too, so `mcp__*` and the resource tools name every one, leaving the
/// list to limit Pi's own tools. A rendered `--no-tools` would switch MCP off, so it becomes a
/// list of these alone. A plain list registers `codemode` and `tool_search` only when it names
/// them, so it names each one Pi turns on for the served exposures: `codemode` for a
/// `codemode` tool and `tool_search` for a `deferred` one.
fn keep_mcp_tools(
    args: &mut Vec<String>,
    served: &[crate::mcp::launch_env::Served],
    server_mark: Option<crate::mcp::catalog::LoadMode>,
    code_mode: Option<bool>,
) {
    let Some(at) = args
        .iter()
        .position(|arg| arg == "--tools" || arg == "--no-tools")
    else {
        return;
    };
    if args[at] == "--no-tools" {
        args.splice(at..=at, ["--tools".to_owned(), String::new()]);
    }
    let Some(list) = args.get_mut(at + 1) else {
        return;
    };
    let tools = tool_exposures(served, server_mark, code_mode);
    let exposed = |wanted: &str| tools.iter().any(|(_, exposure)| *exposure == wanted);
    let discovery = [
        ("codemode", exposed("codemode")),
        ("tool_search", exposed("deferred")),
    ];
    let names = [
        "mcp__*",
        "list_mcp_resources",
        "list_mcp_resource_templates",
        "read_mcp_resource",
    ]
    .into_iter()
    .chain(
        discovery
            .into_iter()
            .filter(|(_, on)| *on)
            .map(|(name, _)| name),
    );
    for name in names {
        if list.split(',').any(|listed| listed == name) {
            continue;
        }
        if !list.is_empty() {
            list.push(',');
        }
        list.push_str(name);
    }
}

impl crate::agents::capabilities::HookCapability for PiAdapter {
    fn hook_env_keys(&self) -> &'static [&'static str] {
        &["PI_AGENT_DIR", "PI_CODING_AGENT_SESSION_DIR"]
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        _login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        // The rpiv questionnaire and in-turn extension dialogs block on native
        // UI. Ordinary tool calls remain neutral, and headless calls cannot
        // strand a waiting row.
        let has_ui = payload.get("has_ui").and_then(Value::as_bool) != Some(false);
        let ask_kind = match event_name {
            "tool_call" if has_ui => self
                .spec()
                .blocking_tool_kind(payload.get("tool_name").and_then(Value::as_str)),
            "ui_prompt_start" if has_ui => Some(AskKind::Question),
            _ => None,
        };
        let mut decoded = decode_catalog_hook(PI_HOOKS, event_name, ask_kind);
        let agent_id = optional_payload_string(payload, &["session_id"]);
        decoded.set_routing(
            HookRouting::session(agent_id.map(Into::into))
                .with_worktree(optional_payload_string(payload, &["worktree_path", "cwd"])),
        );
        let questions = if event_name == "tool_call" && has_ui {
            payload
                .get("tool_name")
                .and_then(Value::as_str)
                .and_then(|tool_name| ask::question_detail(tool_name, payload.get("tool_input")?))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let ui_prompt_title = (event_name == "ui_prompt_start" && has_ui)
            .then(|| optional_payload_string(payload, &["ui_prompt_title"]))
            .flatten()
            .and_then(|title| non_empty_trimmed(&title));
        decoded.set_ask(questions, ui_prompt_title.clone());
        decoded.set_native_answers(
            (event_name == "tool_execution_end"
                && payload.get("tool_name").and_then(Value::as_str) == Some("ask_user_question"))
            .then(|| ask::answer_detail(payload))
            .flatten(),
        );
        if matches!(event_name, "subagent_started" | "subagent_stopped") {
            let (signal, subagent_outcome) = if event_name == "subagent_started" {
                (LifecycleSignal::SubagentStarted, None)
            } else {
                let payload_errored = payload
                    .get("errored")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let stop_reason = optional_payload_string(payload, &["stop_reason"]);
                let outcome = match stop_reason.as_deref() {
                    Some("aborted") => Some(crate::agents::SubagentOutcome::Cancelled),
                    Some("error" | "length") => Some(crate::agents::SubagentOutcome::Failed),
                    Some("stop" | "toolUse") if !payload_errored => {
                        Some(crate::agents::SubagentOutcome::Succeeded)
                    }
                    _ => None,
                };
                let errored = match outcome {
                    Some(crate::agents::SubagentOutcome::Failed) => true,
                    Some(
                        crate::agents::SubagentOutcome::Succeeded
                        | crate::agents::SubagentOutcome::Cancelled,
                    ) => false,
                    None => payload_errored,
                };
                (LifecycleSignal::SubagentStopped { errored }, outcome)
            };
            let (agent_id, parent_agent_id) = match resolve_subagent_identity(
                self.spec().kind,
                event_name,
                payload.get("subagent_id").and_then(Value::as_str),
                payload.get("session_id").and_then(Value::as_str),
                payload,
            ) {
                SubagentIdentity::Resolved {
                    agent_id,
                    parent_agent_id,
                } => (agent_id, parent_agent_id),
                SubagentIdentity::Quarantined => return Ok(decoded),
            };
            let mut observation = AgentLifecycleObservation::new(Some(agent_id), signal)
                .with_worktree_from_payload(payload);
            observation.parent_agent_id = Some(parent_agent_id);
            observation.subagent_outcome = subagent_outcome;
            observation.task = optional_payload_string(payload, &["subagent_label"])
                .and_then(|value| non_empty_trimmed(&value));
            decoded.attach_lifecycle(observation);
            return Ok(decoded);
        }
        if payload_has_context_observation(payload) || event_name == "session_compact" {
            decoded.set_observed_context(pi_observed_context_for_event(
                self.spec().kind,
                Some(event_name),
                payload,
            ));
        }

        let parsed = payloads::parse_payload(payload);
        let tool_name = payload.get("tool_name").and_then(Value::as_str);
        if event_name == "tool_call" && ask_kind.is_none() {
            let cwd = decoded.routing().worktree_path().map(str::to_owned);
            decoded.set_tool_start(crate::agent_activity::ToolUse::from_parts(
                tool_name,
                payload.get("tool_input"),
                cwd.as_deref(),
            ));
        }
        let signal = match event_name {
            "session_start" => Some(LifecycleSignal::Registered),
            "before_agent_start" => Some(LifecycleSignal::TurnStarted { turn_id: None }),
            "agent_settled" if parsed.stop_reason.as_deref() == Some("aborted") => {
                Some(LifecycleSignal::TurnInterrupted { turn_id: None })
            }
            "agent_settled" => Some(LifecycleSignal::TurnEnded {
                errored: payloads::agent_end_errored(&parsed),
                parked_on_background: false,
                turn_id: None,
            }),
            "tool_call" => ask_kind.map(|kind| LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                ask_id: None,
                detail: None,
                native_key: optional_payload_string(payload, &["tool_call_id"]),
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            }),
            "ui_prompt_start" => ask_kind.map(|kind| LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                ask_id: None,
                detail: ui_prompt_title,
                native_key: optional_payload_string(payload, &["ui_prompt_id"]),
                granted_mode: None,
                permission_tool: None,
                plan_excerpt: None,
            }),
            // Unnamed, so the closed dialog clears only its own keyed wait and
            // never counts as a tool call.
            "ui_prompt_end" => Some(LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                native_key: optional_payload_string(payload, &["ui_prompt_id"]),
                turn_id: None,
            }),
            "tool_execution_end" if tool_name == Some("ask_user_question") => {
                Some(LifecycleSignal::ToolUsed {
                    effect: ToolEffect::Observed,
                    name: tool_name.map(ToOwned::to_owned),
                    native_key: optional_payload_string(payload, &["tool_call_id"]),
                    turn_id: None,
                })
            }
            "tool_execution_end" => Some(LifecycleSignal::ToolUsed {
                effect: self.spec().tool_effect(payload),
                name: tool_name.map(ToOwned::to_owned),
                native_key: optional_payload_string(payload, &["tool_call_id"]),
                turn_id: None,
            }),
            "session_before_compact" => Some(LifecycleSignal::Compacting),
            "session_compact" => Some(LifecycleSignal::CompactionEnded {
                auto: parsed
                    .compaction_reason
                    .as_ref()
                    .and_then(payloads::PiCompactionReason::auto_flag),
                failed: false,
                echo: false,
            }),
            "session_compact_failed" => Some(LifecycleSignal::CompactionEnded {
                auto: parsed
                    .compaction_reason
                    .as_ref()
                    .and_then(payloads::PiCompactionReason::auto_flag),
                failed: true,
                echo: false,
            }),
            "session_shutdown" => Some(LifecycleSignal::Ended),
            _ => None,
        };
        let Some(signal) = signal else {
            return Ok(decoded);
        };
        let agent_id = decoded.event_agent_id().cloned();
        let mut observation =
            AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
        if event_name == "session_start" {
            observation.origin = parsed
                .reason
                .as_deref()
                .and_then(payloads::decode_session_origin);
        } else if event_name == "session_shutdown" {
            observation.end_reason = parsed
                .reason
                .as_deref()
                .and_then(payloads::decode_end_reason);
        }
        observation.task = sanitize_user_prompt(parsed.prompt.as_deref());
        observation.prompt = SanitizedPrompt::new(parsed.prompt.as_deref());
        if let Some(reading) = pi_reading(&parsed, Timestamp::UNIX_EPOCH) {
            observation.usage =
                AgentUsageSummary::from_reading(reading).with_context_window(parsed.context_window);
        } else if event_name == "session_compact" {
            observation.usage =
                AgentUsageSummary::cleared().with_context_window(parsed.context_window);
        } else {
            observation.usage.context_window = parsed.context_window;
        }
        observation.launch.model = parsed.model;
        observation.launch.effort = parsed.effort;
        decoded.set_final_message(
            (event_name == "agent_settled")
                .then_some(parsed.last_assistant_message)
                .flatten()
                .as_deref()
                .and_then(non_empty_trimmed),
        );
        decoded.set_turn_error(
            (event_name == "agent_settled" && parsed.stop_reason.as_deref() != Some("aborted"))
                .then_some(parsed.error_message.as_deref())
                .flatten()
                .and_then(cap_turn_error_label)
                .map(|label| AgentTurnError::classified(Timestamp::now(), Some(label), None)),
        );
        decoded.attach_lifecycle(observation);
        Ok(decoded)
    }

    fn answer_actions(&self) -> AnswerActions {
        ask::ANSWER_ACTIONS
    }
}

impl crate::agents::capabilities::InstallationCapability for PiAdapter {
    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&PI_MANAGED_SOURCE)
    }
}

impl crate::agents::capabilities::TranscriptCapability for PiAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        transcript::parse_messages(lines)
    }
}

impl crate::agents::capabilities::ContextCapability for PiAdapter {
    fn observe_context(&self, source: &str, payload: &Value) -> Option<super::ContextObservation> {
        pi_observed_context(source, payload)
    }
}

impl crate::agents::capabilities::AccountCapability for PiAdapter {
    fn has_quota_surface(&self, sub_provider: &str) -> bool {
        crate::agents::delegated_account::Adapter::Pi.has_quota_surface(sub_provider)
    }

    fn probe_account(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::account::AccountProbe {
        account::probe(login_env)
    }

    #[cfg(test)]
    fn probe_used_provider(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Option<(&'static str, Option<String>)> {
        Some(account::used_provider(login_env).into_trace_tuple())
    }

    fn account_inputs_stamp(&self, login_env: &BTreeMap<String, String>) -> Option<u64> {
        account::inputs_stamp(login_env)
    }

    fn probe_account_usage(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::AccountUsageProbe {
        account::probe_usage(login_env, None)
    }

    fn probe_account_usage_for(
        &self,
        login_env: &BTreeMap<String, String>,
        sub_provider: Option<&str>,
    ) -> crate::agents::AccountUsageProbe {
        account::probe_usage(login_env, sub_provider)
    }
}

impl crate::agents::capabilities::SpendingCapability for PiAdapter {
    fn spending_session_id<'p>(&self, path: &'p Path) -> Option<&'p str> {
        let (_, id) = path.file_stem()?.to_str()?.rsplit_once('_')?;
        uuid::Uuid::parse_str(id).ok().map(|_| id)
    }

    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        spend::pi_session_roots(login_env)
            .into_iter()
            .flat_map(|root| crate::agents::spending::SpendingSource::tree(root, "**/*.jsonl"))
            .collect()
    }

    /// Pi's present non-negative `costUSD` is authoritative. Token-bearing
    /// records without a usable direct cost fall back to the shared price book.
    /// The resume cursor carries the session header cwd so appended usage
    /// entries retain their workspace origin.
    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&crate::agents::spending::SpendCursor>,
        prices: &PriceBook,
    ) -> crate::agents::spending::SpendParse {
        spend::parse(path, resume, prices)
    }
}

fn pi_reading(parsed: &payloads::PiHookPayload, observed_at: Timestamp) -> Option<ContextReading> {
    CallSplit::new(
        parsed.input_tokens,
        parsed.cache_write_input_tokens,
        parsed.cache_read_input_tokens,
        parsed.output_tokens,
    )
    .map(|call| ContextReading::from_call(call, observed_at))
}

fn pi_observed_context(source: &str, payload: &Value) -> Option<super::ContextObservation> {
    let event_name = payload.get("hook_event_name").and_then(Value::as_str);
    pi_observed_context_for_event(source, event_name, payload)
}

fn pi_observed_context_for_event(
    source: &str,
    event_name: Option<&str>,
    payload: &Value,
) -> Option<super::ContextObservation> {
    let parsed = payloads::parse_payload(payload);
    let agent_id = parsed.session_id.clone()?;
    let model_provider = parsed.model_provider.as_deref().and_then(non_empty_trimmed);
    let sub_provider = parsed.provider.as_deref().and_then(non_empty_trimmed);
    let observed_at = Timestamp::now();
    let tokens = if let Some(reading) = pi_reading(&parsed, observed_at) {
        Some(AgentTokenUsage::from_reading(reading).with_context_window(parsed.context_window))
    } else if event_name == Some("session_compact") {
        Some(AgentTokenUsage::cleared(observed_at).with_context_window(parsed.context_window))
    } else {
        parsed
            .context_window
            .map(|window| AgentTokenUsage::default().with_context_window(Some(window)))
    };
    let cost = parsed
        .total_cost_usd
        .filter(|cost| *cost > 0.0)
        .map(|total_cost_usd| AgentCost {
            total_cost_usd: Some(total_cost_usd),
            ..AgentCost::default()
        });
    let windows = parsed
        .rate_limits
        .iter()
        .map(payloads::PiRateLimitWindow::to_domain)
        .collect::<Vec<_>>();
    let rate_limits = (!windows.is_empty()).then_some(AgentRateLimits { windows });
    if parsed.model.is_none()
        && model_provider.is_none()
        && sub_provider.is_none()
        && parsed.session_name.is_none()
        && parsed.effort.is_none()
        && parsed.last_cache_write.is_none()
        && tokens.is_none()
        && cost.is_none()
        && rate_limits.is_none()
    {
        return None;
    }
    let context = AgentContext {
        session_name: parsed.session_name,
        model_id: parsed.model,
        model_provider,
        sub_provider,
        effort: parsed.effort,
        fast: parsed.fast,
        last_cache_write: parsed.last_cache_write,
        cost,
        tokens,
        rate_limits,
        ..AgentContext::new(source, observed_at)
    };
    super::ContextObservation::new(agent_id, context)
}

// Pi's global discovery directory under the login's home, never the
// project-local `<project>/.pi/extensions/`, so the project trust hash is
// untouched. `RIMZ_PI_EXTENSION` points tests and tooling elsewhere.
fn pi_extension_path(login_env: &BTreeMap<String, String>) -> Result<PathBuf> {
    if let Some(path) = login_env
        .get("RIMZ_PI_EXTENSION")
        .filter(|path| !path.is_empty())
    {
        return Ok(PathBuf::from(path));
    }
    PiAdapter
        .config_home(login_env)
        .map(|home| home.join("extensions/rimz.ts"))
        .ok_or_else(|| super::AgentErr::Install {
            agent: "pi",
            reason: "$PI_CODING_AGENT_DIR and $HOME are not set; cannot resolve Pi extension"
                .to_owned(),
        })
}

// Capabilities this agent has no behavior for; every method keeps its
// default from `agents::capabilities`.
impl crate::agents::capabilities::RuntimeControlCapability for PiAdapter {}
impl crate::agents::capabilities::SessionCapability for PiAdapter {}

#[cfg(test)]
mod tests;
