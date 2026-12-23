//! Grok Build 2.0.x unified hooks, launch parity, reversible statusline and MCP install,
//! `agent-host` sessions, account identity, quota probe, and completed-turn spend.

mod account;
mod folder_trust;
mod install;
mod paths;
mod payloads;
mod permissions;
mod session;
mod spend;
mod statusline;
mod transcript;
mod usage;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

use crate::agents::capabilities::*;
use crate::agents::payload::decode_or_default;

use super::context::reading::{ChannelReadingShape, ContextReadingShape, OccupancyMeasure};
use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, ConcernCoverage, CoverageAnnotations,
    DecoderObservations, HookContextReply, HookCoverage, HookInstallSupport, LifecycleAnnotations,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanLabel, RealtimeCostReconciliation,
    RemoteControlCapability, RequestStartRecord, SamePaneSessionPolicy, ThreadKey,
    ToolClassification, TurnLifecycleReadiness, UserCoverage,
};
use super::hook_types::{HookEventSpec, decode_catalog_hook};
use super::lifecycle::{AskKind, LifecycleSignal, ToolEffect};
use super::{
    AgentLifecycleObservation, AgentTokenUsage, AgentTurnError, BackgroundShellReport, FieldPatch,
    HookOutput, HookRouting, LocalContextPatch, LocalContextRefresh, LocalContextRefreshCtx,
    LocalSessionObservation, LocalTokenPatch, RefreshTrigger, Result, SanitizedPrompt,
    SessionOrigin, TranscriptMessage, TurnErrorClass, non_empty_trimmed,
};
use crate::ids::AgentSessionId;

static GROK_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Settings {
        translate: permissions::translate,
    },
    host_skills: crate::agents::skills::HostSkills::Unsupported,
    kind: "grok",
    aliases: &[],
    display_name: "Grok",
    brand: Brand {
        emblem: None,
        color: 15,
        color_rgb: (0xff, 0xff, 0xff),
    },
    plan_label: PlanLabel::Prefixed { prefix: "Grok" },
    plan_capacities: None,
    expected_windows: &[],
    tools: ToolClassification {
        input_key: None,
        mutating: &[
            "search_replace",
            "write",
            "edit_notebook",
            "hashline_edit",
            "apply_patch",
            "Write",
            "StrReplace",
            "MultiStrReplace",
            "EditNotebook",
            "ApplyPatch",
            "MultiEdit",
            "Delete",
            "run_terminal_command",
            "run_terminal_cmd",
            "Shell",
            "Execute",
            "WriteShellStdin",
            "AwaitShell",
            "CopyToBox",
        ],
        editing: &[
            "search_replace",
            "write",
            "edit_notebook",
            "hashline_edit",
            "apply_patch",
            "Write",
            "StrReplace",
            "MultiStrReplace",
            "EditNotebook",
            "ApplyPatch",
            "MultiEdit",
            "Delete",
        ],
        blocking: &[],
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
        context_reading: ContextReadingShape::Uniform(ChannelReadingShape::OccupancyOnly(
            OccupancyMeasure::ProviderFigure,
        )),
        hook_install: HookInstallSupport::Managed,
        authoritative_account_spend: true,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Replace,
        account_login_surface: true,
        hook_context: Some(HookContextReply::HookSpecificOutput { event_name: false }),
        prompt_context: false,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: true,
        context_lags_compaction: false,
        lifecycle_reports_fill: false,
        registers_lazily: false,
        reports_start_on_resume: true,
        local_session_discovery: LocalSessionDiscovery::FullScan,
        daemon_hooked_sessions: false,
        transcript_origin_override: false,
        direct_account_usage: true,
        same_pane_session: SamePaneSessionPolicy::KeepPrimary,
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
            plan_approval_ask: true,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: true,
            session_end_reason: true,
            request_retry: false,
            native_child_lifecycle: true,
            native_child_outcome: true,
            native_child_cost: false,
            background_shells: true,
            background_scripts: false,
        },
    },
    coverage: GROK_COVERAGE,
    user_coverage: GROK_USER_COVERAGE,
    lifecycle_hooks: GROK_LIFECYCLE_HOOKS,
    default_context_window: None,
    default_model: None,
    process_names: &["grok", "xai-grok-pager"],
    bin_names: &["grok"],
    bin_identity: None,
    extra_bin_dirs: &[],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        definitions: crate::agents::definition::DefinitionSpec {
            prefixes: &["grok-"],
            home_series: Some("Grok"),
            tools: crate::agents::definition::DefinitionTools::Optional(
                permissions::render_definition_tools,
            ),
            ..crate::agents::definition::DefinitionSpec::EMPTY
        },
        program: Some("grok"),
        fixed_args: &[],
        prompt: super::PromptStyle::PositionalAfterDoubleDash,
        resume: Some(super::SessionCommand {
            before_id: &["grok", "--resume"],
            after_id: &[],
        }),
        fork: Some(super::SessionCommand {
            before_id: &["grok", "--resume"],
            after_id: &["--fork-session"],
        }),
        permission: super::LaunchPermissionArgs {
            ask: &["--permission-mode", "default"],
            auto: &["--permission-mode", "auto"],
            yolo: &["--yolo"],
            plan: &["--permission-mode", "plan"],
            flags: &[
                "--permission-mode",
                "--always-approve",
                "--yolo",
                "--dangerously-skip-permissions",
            ],
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Unsupported,
            model: Some(super::StaticPresetMatcher::Flag(&["--model"])),
            effort: Some(super::StaticPresetMatcher::Flag(&["--reasoning-effort"])),
            system_prompt_file: Some(super::StaticPresetMatcher::Flag(&[
                "--system-prompt-file",
                "--system-prompt",
                "--system-prompt-override",
            ])),
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: Some(super::DeliverRecipes {
            send_now: Some(&[
                crate::pane::keys::KeyStep::now(crate::pane::keys::NamedKey::Enter),
                crate::pane::keys::KeyStep::after_ms(1000, crate::pane::keys::NamedKey::Enter),
            ]),
            queue: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Enter,
            )]),
            slash_command: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::Enter,
            )]),
            interrupt: Some(&[crate::pane::keys::KeyStep::now(
                crate::pane::keys::NamedKey::CtrlC,
            )]),
        }),
        compact: Some(super::CompactRecipe {
            token: "/compact",
            guidance: super::CompactGuidance::Trailing,
            continuation: super::CompactContinuation::SeparatePrompt,
            mid_turn: super::CompactMidTurn::InterruptThenCommand,
        }),
    },
};

const GROK_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "SessionStart/UserPromptSubmit/Stop/StopFailure/StopCancelled",
    },
    permission: ConcernCoverage::Wired {
        via: "Notification:permission_prompt",
    },
    plan_approval: ConcernCoverage::Wired {
        via: "Notification:Plan approval requested",
    },
    user_question: ConcernCoverage::Wired {
        via: "Notification:elicitation_dialog",
    },
    answer: ConcernCoverage::Unsupported {
        reason: "answer in the native Grok pane",
    },
    compaction: ConcernCoverage::Wired {
        via: "PreCompact/PostCompact",
    },
    subagents: ConcernCoverage::Partial {
        via: "SubagentStart + correlated child turn reports",
        gap: "child completion depends on the recorded spawning parent",
    },
    launch_reminders: ConcernCoverage::Wired { via: "--rules" },
    background_parking: ConcernCoverage::Wired {
        via: "Stop.backgroundTasks (probed) + Stop.sessionCrons (doc-derived)",
    },
    background_shells: ConcernCoverage::Wired {
        via: "Stop.backgroundTasks[type=shell] snapshots",
    },
    session_end: ConcernCoverage::Wired { via: "SessionEnd" },
    idle_notification: ConcernCoverage::Wired {
        via: "Notification:idle_prompt",
    },
    context_usage: ConcernCoverage::Wired {
        via: "statusline context_window payload + session.sqlite window + usage.json session totals",
    },
    realtime_cost: ConcernCoverage::Partial {
        via: "completed-turn native ticks or local model pricing",
        gap: "no trustworthy mid-turn cost",
    },
    rich_context: ConcernCoverage::Wired {
        via: "statusline push + agent-host meta.json, usage.json, session sidecars, and session.sqlite",
    },
    hook_install: ConcernCoverage::Wired {
        via: "~/.grok/hooks/rimz.json + reversible config.toml statusline and [mcp_servers.rimz]",
    },
    account_spend: ConcernCoverage::Wired {
        via: "auth.json identity + grok usage --json quota + completed-turn dollars",
    },
    tool_stats: ConcernCoverage::Partial {
        via: "PostToolUse + PostToolUseFailure toolName",
        gap: "usage.json carries no historical per-tool breakdown",
    },
    remote_control: ConcernCoverage::Unsupported {
        reason: "ACP and remote control are outside the stock TUI adapter",
    },
};

const GROK_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "the card tracks the session from start through every turn to close",
    },
    live: CapabilityLevel::Partial {
        shows: "context fill, model, effort, session tokens, and completed-turn dollars",
        limit: "fill updates at turn boundaries and dollars land after each turn",
    },
    history: CapabilityLevel::Full {
        note: "past sessions read end to end, with per-turn tokens and dollars in rimz stats",
    },
    account: CapabilityLevel::Full {
        note: "signed-in identity, plan tier, quota window with fill and reset, and completed-turn dollars",
    },
    ask: CapabilityLevel::Full {
        note: "permission, plan, diff-review, and question prompts all reach rimz asks",
    },
    subagents: CapabilityLevel::Partial {
        shows: "children nest live under the parent card with name, task, and tokens",
        limit: "child completion requires correlation with the recorded spawning parent",
    },
};

const GROK_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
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
    subagent_started: HookCoverage::Native {
        event: "SubagentStart",
    },
    subagent_stopped: HookCoverage::Derived {
        via: "child turn report + shared subagent correlation",
        gap: "the child envelope carries no parent identity",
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

const RIMZ_HOOK_COMMAND: &str = "rimz hooks feed --source grok";
const RIMZ_HOOK_MARKER: &str = "rimz hooks feed --source grok";
const STATUS_LINE_COMMAND: &str = "rimz statusline feed --source grok";
const RIMZ_STATUS_LINE_MARKER: &str = "rimz statusline feed --source grok";

const GROK_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle("SessionStart", r#"{"sessionId":"s1"}"#).progress(),
    HookEventSpec::lifecycle("UserPromptSubmit", r#"{"sessionId":"s1","prompt":"hello"}"#)
        .progress(),
    HookEventSpec::lifecycle(
        "PostToolUse",
        r#"{"sessionId":"s1","toolName":"search_replace"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "PostToolUseFailure",
        r#"{"sessionId":"s1","toolName":"search_replace","error":"failed"}"#,
    )
    .progress(),
    HookEventSpec::blocking(
        "Notification",
        r#"{"sessionId":"s1","notificationType":"permission_prompt","message":"Tool permission requested"}"#,
        AskKind::Permission,
    )
    .with_lifecycle_fallback(),
    HookEventSpec::lifecycle(
        "StopFailure",
        r#"{"sessionId":"s1","error":"server_error","errorDetails":"HTTP 500"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "StopCancelled",
        r#"{"sessionId":"s1","reason":"user_interrupt","cancelledBy":"user"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("Stop", r#"{"sessionId":"s1","reason":"end_turn"}"#).progress(),
    HookEventSpec::lifecycle(
        "SubagentStart",
        r#"{"sessionId":"s1","subagentId":"child"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "SubagentStop",
        r#"{"sessionId":"child","subagentId":"child","subagentType":"explore"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("PreCompact", r#"{"sessionId":"s1","source":"auto"}"#),
    HookEventSpec::lifecycle("PostCompact", r#"{"sessionId":"s1","source":"auto"}"#).progress(),
    HookEventSpec::lifecycle("SessionEnd", r#"{"sessionId":"s1"}"#).session_ended(),
];

const KNOWN_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "Notification",
    "StopFailure",
    "StopCancelled",
    "Stop",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "SessionEnd",
    "PermissionDenied",
];

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct GrokAdapter;

impl crate::agents::capabilities::CoreCapability for GrokAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &GROK_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        super::AdapterConformance {
            classification: tests::classification_corpus(),
            spend: Some(super::SpendFixture {
                session_id: "s1",
                file_name: "agent-host/sessions/s1/usage.json",
                body: super::SpendFixtureBody::Jsonl(
                    r#"{"sessionId":"s1","updatedAt":"2026-12-01T15:11:27Z","turns":[{"turnNumber":1,"endedAt":"2026-12-01T15:11:27Z","turnId":"t1","inputTokens":13789,"outputTokens":27,"cachedReadTokens":2560,"cacheCreationTokens":0,"reasoningTokens":26,"totalTokens":13816,"modelCalls":1,"turnCount":1,"primaryModelId":"grok-4.7","modelUsage":{"grok-4.7":{"inputTokens":13789,"outputTokens":27,"cachedReadTokens":2560,"cacheCreationTokens":0,"reasoningTokens":26,"totalTokens":13816,"modelCalls":1}}}]}"#,
                ),
            }),
            context_model: vec![
                // Full 2.0.6 capture shape plus `effort.level` (omitted on grok-4.7)
                // so conformance pins push model/effort separation alongside local refresh.
                super::ContextModelFixture {
                    effort: "high",
                    producer: super::ContextModelProducer::Push {
                        source: "grok",
                        payload: serde_json::json!({
                            "schema_version": 1,
                            "cwd": "/workspace/project",
                            "session_id": "019d0000-0000-7000-8000-000000000001",
                            "session_name": "Simple ping connectivity check",
                            "prompt_id": "prompt-1",
                            "model": { "id": "grok-4.7", "display_name": "Grok 4.7" },
                            "effort": { "level": "high" },
                            "workspace": {
                                "current_dir": "/workspace/project",
                                "repo_root": "/workspace/project",
                                "branch": "main",
                                "repo": { "host": "github.com", "owner": "org", "name": "project" }
                            },
                            "version": "2.0.6",
                            "cost": { "total_duration_ms": 12450, "total_api_duration_ms": 4200, "total_cost_usd": 0.012 },
                            "context_window": {
                                "context_window_size": 256000,
                                "context_tokens": 20345,
                                "session_input_tokens": 20345,
                                "session_output_tokens": 30,
                                "session_usage": {
                                    "input_tokens": 17785,
                                    "output_tokens": 30,
                                    "cache_creation_input_tokens": 0,
                                    "cache_read_input_tokens": 2560
                                },
                                "used_percentage": 8,
                                "remaining_percentage": 92,
                                "auto_compact_threshold_percent": 85
                            },
                            "turn": { "started_at_ms": 1796137800000_i64 },
                            "trigger": "state"
                        }),
                    },
                },
                super::ContextModelFixture {
                    effort: "high",
                    producer: super::ContextModelProducer::Local {
                        agent_id: "s1",
                        files: vec![
                            (
                                "agent-host/projects/work/agent-transcripts/s1/s1.jsonl",
                                r#"{"role":"user","message":{"content":[{"type":"text","text":"<timestamp>2026-12-01T15:10:00Z</timestamp>\n<user_query>\nhello\n</user_query>"}]}}"#,
                            ),
                            (
                                "agent-host/sessions/s1/meta.json",
                                r#"{"schemaVersion":1,"sessionId":"s1","title":"Check tests","workspacePaths":["/work"]}"#,
                            ),
                            ("agent-host/sessions/s1/grok-session-model", "grok-4.6\n"),
                            (
                                "agent-host/sessions/s1/grok-session-effort",
                                "grok-4.6\nhigh\n",
                            ),
                        ],
                        home_env: &["GROK_HOME"],
                    },
                },
            ],
            local_session: Some(session::fixture_observation()),
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::LaunchCapability for GrokAdapter {
    fn shared_home_entries(&self) -> &'static [SharedHomeEntry] {
        &[
            SharedHomeEntry {
                name: "config.toml",
                kind: SharedHomeKind::File,
            },
            SharedHomeEntry {
                name: "hooks-paths",
                kind: SharedHomeKind::File,
            },
            SharedHomeEntry {
                name: "trusted_folders.toml",
                kind: SharedHomeKind::File,
            },
            SharedHomeEntry {
                name: "keybindings.toml",
                kind: SharedHomeKind::File,
            },
            SharedHomeEntry {
                name: "sandbox.toml",
                kind: SharedHomeKind::File,
            },
            SharedHomeEntry {
                name: "hooks",
                kind: SharedHomeKind::Dir,
            },
            SharedHomeEntry {
                name: "skills",
                kind: SharedHomeKind::Dir,
            },
            SharedHomeEntry {
                name: "commands",
                kind: SharedHomeKind::Dir,
            },
            SharedHomeEntry {
                name: "rules",
                kind: SharedHomeKind::Dir,
            },
        ]
    }

    // A Grok account is always standalone, so only `shared_home_entries` ever
    // link. These are the names where a link would cross accounts (credentials,
    // policy) or point two daemons at one socket or database, listed so the
    // reconciler removes one made by hand.
    fn private_home_entries(&self) -> &'static [&'static str] {
        &[
            "auth.json",
            "mcp_credentials.json",
            "agent-host",
            "daemon",
            "sessions",
            "leader.sock",
            "active_sessions.json",
            "managed_config.toml",
            "requirements.toml",
            // The sidecars end in `-shm` and `-wal`, which the `.`-suffix rule misses.
            "worktrees.db",
            "worktrees.db-shm",
            "worktrees.db-wal",
        ]
    }

    fn history_home_entries(&self) -> &'static [&'static str] {
        // Session history lives under `agent-host` beside live daemon sockets
        // and SQLite state, so Grok named accounts stay standalone.
        &[]
    }

    fn named_login_unset_env_keys(&self) -> &'static [&'static str] {
        &["GROK_AUTH_PATH"]
    }

    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["GROK_HOME"]
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        paths::home_from(
            env.get("GROK_HOME").map(std::ffi::OsStr::new),
            env.get("HOME").map(std::ffi::OsStr::new),
        )
    }

    fn min_version(&self) -> Option<super::version::CliVersion> {
        Some(super::version::CliVersion::new(2, 0, 0))
    }

    fn version_upgrade_fix(&self) -> Option<&'static str> {
        Some("run `grok update`")
    }

    fn append_system_text_channel(&self) -> Option<SystemTextChannel> {
        Some(SystemTextChannel::TextFlag {
            flags: vec!["--rules".to_owned(), "--append-system-prompt".to_owned()],
        })
    }

    fn system_prompt_arg_matchers(&self) -> Vec<crate::agents::PresetArgMatcher> {
        vec![
            crate::agents::PresetArgMatcher::Flag(vec!["--system-prompt-file".into()]),
            crate::agents::PresetArgMatcher::TextFlag(vec![
                "--system-prompt".into(),
                "--system-prompt-override".into(),
                "--rules".into(),
                "--append-system-prompt".into(),
            ]),
        ]
    }

    fn configure_launch_args(
        &self,
        request: &crate::agents::capabilities::LaunchArgsRequest<'_>,
        extra_args: &mut Vec<String>,
    ) {
        if request.disable_native_subagents && !extra_args.iter().any(|arg| arg == "--no-subagents")
        {
            let insert_at = extra_args
                .iter()
                .position(|arg| arg == "--")
                .unwrap_or(extra_args.len());
            extra_args.insert(insert_at, "--no-subagents".to_owned());
        }
        if request.disable_native_ask {
            permissions::disallow_native_tool(extra_args, "AskQuestion");
        }
    }

    fn configure_launch_settings(
        &self,
        request: &crate::agents::capabilities::LaunchSettingsRequest<'_>,
        _paths: (&Path, &Path),
        extra_args: &mut Vec<String>,
        _artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<(), crate::agents::skills::LaunchSettingsErr> {
        permissions::apply_tool_rules(extra_args, request.allowed_tools);
        if request.routine_rimz_dirs.is_some() {
            permissions::apply_routine_rimz(extra_args);
        }
        Ok(())
    }

    fn takes_mcp_servers(&self) -> bool {
        true
    }

    fn serves_mcp_from_launch_env(&self) -> bool {
        true
    }

    fn launch_env_server_stale(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        use crate::agents::ShippedMcpState;
        use crate::agents::managed_source::ManagedIntegration;

        let shipped = install::GrokManagedIntegration.shipped_mcp_server(login_env)?;
        match shipped.state {
            ShippedMcpState::Current => None,
            ShippedMcpState::Missing => install::GrokManagedIntegration
                .managed_artifacts_present(login_env)
                .then(|| {
                    format!(
                        "Grok's config {} has no RimZ MCP server table yet, so this launch \
                         reaches RimZ through its skills: run `rimz hooks install grok`",
                        shipped.config.display()
                    )
                }),
            ShippedMcpState::Drifted => Some(format!(
                "the `[mcp_servers.rimz]` table in {} differs from the one this rimz ships, so \
                 this launch reaches RimZ through its skills: run `rimz hooks install grok`",
                shipped.config.display()
            )),
            ShippedMcpState::Disabled { reason, fix } => Some(format!(
                "{reason}, so this launch reaches RimZ through its skills: run `{fix}`"
            )),
        }
    }

    fn mcp_tool_load(&self, _env: &BTreeMap<String, String>, _tool: &str) -> Option<&'static str> {
        Some("default")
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
        const LOAD_MODE_UNAPPLIED: &str =
            "Grok exposes every MCP tool through GetMcpTools, so it takes no tool load mode";

        if launch.server.as_ref().is_some_and(|server| server.grant) {
            permissions::push_allow_rule(
                extra_args,
                format!("MCPTool({}__*)", crate::mcp::catalog::SERVER_NAME),
            );
        }
        let warnings = crate::config::mcps_limit(launch.mcps)
            .then(|| {
                "Grok cannot limit its own MCP servers per launch: the profile's mcps list \
                 applies to RimZ's capabilities only, and Grok loads every server it configures"
                    .to_owned()
            })
            .into_iter()
            .collect();
        let unapplied = launch.unapplied_marks(LOAD_MODE_UNAPPLIED, Some(LOAD_MODE_UNAPPLIED));
        Ok((warnings, unapplied))
    }
}

impl crate::agents::capabilities::HookCapability for GrokAdapter {
    fn recognizes_hook_payload(&self, payload: &Value) -> bool {
        payload.get("hookEventName").is_some() && payload.get("workspaceRoot").is_some()
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let canonical = canonical_event_name(event_name);
        let parsed: payloads::HookPayload = decode_or_default(payload);
        let ask_kind = (canonical == "Notification")
            .then(|| notification_ask(&parsed))
            .flatten();
        let mut decoded = decode_catalog_hook(GROK_HOOKS, &canonical, ask_kind);
        let worktree_path = parsed.workspace_root.clone().or_else(|| parsed.cwd.clone());
        decoded.set_routing(
            HookRouting::session(parsed.session_id.clone().map(Into::into))
                .with_worktree(worktree_path.clone()),
        );
        decoded.set_turn_error(
            match canonical.as_str() {
                "StopFailure" => parsed.error_details.as_deref().or(parsed.error.as_deref()),
                _ => None,
            }
            .map(|raw_label| {
                let label = non_empty_trimmed(raw_label)
                    .map(|label| label.chars().take(160).collect::<String>());
                AgentTurnError::classified(
                    Timestamp::now(),
                    label,
                    turn_error_verdict(&canonical, parsed.error.as_deref()),
                )
            }),
        );
        let root_id = parsed.session_id.as_deref().and_then(non_empty_trimmed);
        let child_id = parsed.subagent_id.as_deref().and_then(non_empty_trimmed);
        let is_child = parsed.subagent_type.is_some()
            || child_id.is_some()
            || matches!(canonical.as_str(), "SubagentStart" | "SubagentStop");
        let settle = (canonical == "Notification"
            && parsed.notification_type.as_deref() == Some("idle_prompt")
            && parsed.subagent_type.is_none())
        .then(|| parsed.timestamp.as_deref().and_then(|raw| raw.parse().ok()))
        .flatten()
        .map(|at| super::TurnSettle {
            at,
            outcome: super::TurnSettleOutcome::Interrupted,
        });
        let raw_permission_mode = (!is_child)
            .then(|| {
                parsed
                    .permission_mode
                    .as_deref()
                    .and_then(non_empty_trimmed)
                    .or_else(|| {
                        payload
                            .get("permission_mode")
                            .and_then(Value::as_str)
                            .and_then(non_empty_trimmed)
                    })
            })
            .flatten();
        let permission_mode_observed = raw_permission_mode.is_some();
        let permission_mode = raw_permission_mode
            .as_deref()
            .and_then(payloads::decode_live_mode);
        if let Some(agent_id) = root_id.as_deref()
            && (settle.is_some() || permission_mode_observed)
        {
            let mut observation = super::ContextObservation::new(
                agent_id,
                super::AgentContext {
                    source: self.spec().kind.to_owned(),
                    settle,
                    permission_mode,
                    ..Default::default()
                },
            );
            if let Some(entry) = observation.as_mut() {
                entry.permission_mode_observed = permission_mode_observed;
            }
            decoded.set_observed_context(observation);
        }
        let Some(signal) = lifecycle_signal(self.spec(), &canonical, &parsed) else {
            return Ok(decoded);
        };
        let is_subagent = canonical == "SubagentStart";
        if is_subagent && (root_id.is_none() || child_id.is_none()) {
            return Ok(decoded);
        }
        let agent_id = if is_subagent {
            child_id.as_deref()
        } else {
            root_id.as_deref()
        }
        .map(AgentSessionId::from);
        let mut observation = AgentLifecycleObservation::new(agent_id, signal);
        if is_subagent {
            observation.parent_agent_id = root_id.as_deref().map(AgentSessionId::from);
        }
        observation.subagent_outcome = match canonical.as_str() {
            "SubagentStop" => Some(crate::agents::SubagentOutcome::Succeeded),
            "Stop" if parsed.subagent_type.is_some() => {
                Some(crate::agents::SubagentOutcome::Succeeded)
            }
            "StopFailure" if parsed.subagent_type.is_some() => {
                Some(crate::agents::SubagentOutcome::Failed)
            }
            "StopCancelled" if parsed.subagent_type.is_some() => {
                Some(crate::agents::SubagentOutcome::Cancelled)
            }
            _ => None,
        };
        if canonical == "SessionEnd" && !is_child {
            observation.end_reason = parsed
                .reason
                .as_deref()
                .and_then(payloads::decode_end_reason);
        }
        if canonical == "Stop" && parsed.subagent_type.is_none() {
            observation.background_shells = grok_background_shells(&parsed, Timestamp::now());
        }
        observation.worktree_path = worktree_path;
        observation.prompt = (canonical == "UserPromptSubmit")
            .then(|| SanitizedPrompt::new(parsed.prompt.as_deref()))
            .flatten();
        observation.task = is_subagent
            .then(|| {
                parsed
                    .description
                    .clone()
                    .or_else(|| parsed.subagent_type.clone())
                    .or_else(|| parsed.agent_type.clone())
            })
            .flatten();
        observation.transcript_path = root_id.as_deref().and_then(|session_id| {
            paths::resolve_transcript(
                session_id,
                parsed.transcript_path.as_deref().map(Path::new),
                None,
                login_env,
            )
            .map(|path| path.to_string_lossy().into_owned())
        });
        if canonical == "SessionStart" {
            let session_dir = root_id
                .as_deref()
                .and_then(|session_id| paths::session_dir(session_id, login_env));
            let meta = session_dir
                .as_deref()
                .zip(root_id.as_deref())
                .and_then(|(dir, session_id)| session::read_meta(dir, session_id));
            let fork_parent = session_dir.as_deref().and_then(session::read_fork_parent);
            observation.origin = match parsed.source.as_deref() {
                Some("new") => Some(SessionOrigin::Fresh),
                Some("load") if fork_parent.is_some() => Some(SessionOrigin::Forked),
                _ => None,
            };
            observation.worktree_path = observation.worktree_path.or_else(|| {
                meta.as_ref()
                    .and_then(session::SessionMeta::primary_workspace)
            });
            observation.launch.model = session_dir
                .as_deref()
                .and_then(session::read_model)
                .or_else(|| parsed.model_id.clone());
            observation.launch.effort = session_dir.as_deref().and_then(session::read_effort);
            observation.description = meta.as_ref().and_then(session::SessionMeta::title);
        }
        let root_turn_end = matches!(canonical.as_str(), "Stop" | "StopFailure" | "StopCancelled")
            && parsed.subagent_type.is_none();
        decoded.set_final_message(
            root_turn_end
                .then(|| {
                    parsed
                        .last_assistant_message
                        .as_deref()
                        .and_then(non_empty_trimmed)
                        .or_else(|| {
                            // A teardown `Stop` can omit `lastAssistantMessage`.
                            (canonical == "Stop")
                                .then_some(observation.transcript_path.as_deref())
                                .flatten()
                                .and_then(|path| {
                                    transcript::last_assistant_message(Path::new(path))
                                })
                        })
                })
                .flatten(),
        );
        decoded.attach_lifecycle(observation);
        Ok(decoded)
    }
}

impl crate::agents::capabilities::InstallationCapability for GrokAdapter {
    fn folder_trust(
        &self,
        cwd: &Path,
        repo_root: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<crate::agents::FolderTrust> {
        Some(folder_trust::folder_trust(cwd, repo_root, login_env))
    }

    fn folder_trust_covers_children(&self) -> bool {
        false
    }

    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&install::GrokManagedIntegration)
    }
}

impl crate::agents::capabilities::SessionCapability for GrokAdapter {
    fn discover_local_sessions(
        &self,
        workspaces: &[&Path],
        login_env: &BTreeMap<String, String>,
    ) -> Vec<LocalSessionObservation> {
        session::discover(workspaces, login_env)
    }

    fn resumed_session_id_from_cmdline(&self, cmdline: &str) -> Option<AgentSessionId> {
        resumed_session_id(cmdline)
    }
}

impl crate::agents::capabilities::TranscriptCapability for GrokAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        transcript::parse_messages(lines)
    }

    fn stream_assistant_messages(&self, new_lines: &str) -> Vec<String> {
        transcript::parse_assistant_suffix(new_lines)
    }

    fn session_turns(
        &self,
        path: &Path,
        messages: &[TranscriptMessage],
        entries: &[super::spending::CachedEntry],
        session_id: &str,
        session_open: bool,
        prices: &super::PriceBook,
    ) -> Vec<super::turns::TurnRecord> {
        spend::session_turns(path, messages, entries, session_id, session_open, prices)
    }
}

impl crate::agents::capabilities::ContextCapability for GrokAdapter {
    fn observe_context(&self, source: &str, payload: &Value) -> Option<super::ContextObservation> {
        let parsed = statusline::StatuslinePayload::from_value(payload)?;
        if parsed.is_refresh_interval() {
            return None;
        }
        let session_id = parsed.session_id()?;
        super::ContextObservation::new(session_id, parsed.into_context(source, Timestamp::now()))
    }

    fn local_context_refresh(
        &self,
        _trigger: RefreshTrigger<'_>,
        ctx: &LocalContextRefreshCtx<'_>,
    ) -> Option<LocalContextRefresh> {
        let transcript = paths::resolve_transcript(
            ctx.agent_id,
            ctx.current_transcript_path.map(Path::new),
            ctx.prior_transcript_path.map(Path::new),
            ctx.login_env,
        );
        let session_dir = paths::session_dir(ctx.agent_id, ctx.login_env);
        refresh_resolved_context(transcript.as_deref(), session_dir.as_deref(), ctx)
    }
}

impl crate::agents::capabilities::AccountCapability for GrokAdapter {
    fn probe_account(&self, login_env: &BTreeMap<String, String>) -> super::account::AccountProbe {
        account::probe(login_env)
    }

    fn account_inputs_stamp(&self, login_env: &BTreeMap<String, String>) -> Option<u64> {
        account::inputs_stamp(login_env)
    }

    fn probe_account_usage(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::AccountUsageProbe {
        usage::probe(login_env)
    }

    fn has_quota_surface(&self, _sub_provider: &str) -> bool {
        // Grok's `sub_provider` is an account display label (team/org/email) on
        // a single kind-wide quota surface rather than a backing sub-provider.
        true
    }
}

impl crate::agents::capabilities::SpendingCapability for GrokAdapter {
    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        paths::sessions_root(login_env)
            .map(|root| crate::agents::spending::SpendingSource::tree(root, "*/usage.json"))
            .unwrap_or_default()
    }

    fn transcript_files(&self, login_env: &BTreeMap<String, String>) -> Vec<PathBuf> {
        let mut files = paths::projects_root(login_env)
            .map(|root| {
                crate::agents::spending::SpendingSource::tree(root, "*/agent-transcripts/*/*.jsonl")
            })
            .unwrap_or_default()
            .into_iter()
            .flat_map(|source| source.complete_files())
            .filter(|path| paths::is_root_transcript_path(path))
            .collect::<Vec<_>>();
        files.sort();
        files.dedup();
        files
    }

    fn session_transcript(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        paths::resolve_transcript(session_id, None, prior_path, login_env)
    }

    fn session_spend_transcripts(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        if let Some(usage_path) = paths::session_dir(session_id, login_env)
            .map(|dir| dir.join("usage.json"))
            .filter(|path| path.is_file())
        {
            return vec![usage_path];
        }
        self.session_transcript(session_id, prior_path, login_env)
            .into_iter()
            .collect()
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

fn refresh_resolved_context(
    transcript: Option<&Path>,
    session_dir: Option<&Path>,
    ctx: &LocalContextRefreshCtx<'_>,
) -> Option<LocalContextRefresh> {
    let stat = ctx.changed_transcript(session::combined_stat(transcript, session_dir)?)?;
    let meta = session_dir.and_then(|dir| session::read_meta(dir, ctx.agent_id));
    let usage = session_dir.and_then(spend::read_usage);
    // Only statusline pushes set `model_display_name` for Grok; once live,
    // keep the push's model and effort so local files from an earlier turn
    // never overwrite a live switch.
    let push_model_live = ctx.prior_model_display_name.is_some();
    let model_id = (!push_model_live)
        .then(|| {
            usage
                .as_ref()
                .and_then(spend::latest_model_id)
                .or_else(|| session_dir.and_then(session::read_model))
                .or_else(|| ctx.model_hint.map(ToOwned::to_owned))
        })
        .flatten();
    let effort_patch = if push_model_live {
        FieldPatch::Keep
    } else {
        match session_dir.and_then(session::read_effort_state) {
            Some(Some(effort)) => FieldPatch::Set(effort),
            Some(None) => FieldPatch::Clear,
            None => FieldPatch::Keep,
        }
    };
    let context_window_size = session_dir.and_then(session::read_context_window);
    let session_usage = usage
        .as_ref()
        .and_then(|usage| spend::session_usage(session_dir, usage, ctx.agent_id));
    let tokens = (context_window_size.is_some() || session_usage.is_some()).then(|| {
        AgentTokenUsage::default()
            .with_context_window(context_window_size)
            .with_session_usage(session_usage)
    });
    let prices = super::pricing::cached_book(ctx.shared_pricing_cache_path);
    let cost = session_dir
        .zip(usage.as_ref())
        .and_then(|(dir, usage)| spend::cost_from_usage(dir, usage, ctx.agent_id, &prices));
    Some(LocalContextRefresh {
        context: LocalContextPatch {
            session_preview: meta
                .as_ref()
                .and_then(session::SessionMeta::title)
                .map_or(FieldPatch::Keep, FieldPatch::Set),
            model_display_name: FieldPatch::Keep,
            model_id: model_id.map_or(FieldPatch::Keep, FieldPatch::Set),
            effort: effort_patch,
            tokens: LocalTokenPatch::PreserveEstablished(tokens),
            cost: cost.map_or(FieldPatch::Keep, FieldPatch::Set),
            settle: FieldPatch::Keep,
            ..LocalContextPatch::authoritative_current()
        },
        transcript_path: transcript.map(|path| path.to_string_lossy().into_owned()),
        transcript_stat: Some(stat),
        ..LocalContextRefresh::default()
    })
}

fn notification_ask(payload: &payloads::HookPayload) -> Option<AskKind> {
    match (
        payload.notification_type.as_deref(),
        payloads::notification_label(payload),
    ) {
        (Some("permission_prompt"), Some("Tool permission requested")) => Some(AskKind::Permission),
        (Some("permission_prompt"), Some("Diff review requested")) => Some(AskKind::DiffReview),
        (Some("permission_prompt"), Some("Plan approval requested")) => Some(AskKind::PlanApproval),
        (Some("elicitation_dialog"), Some("User question requested")) => Some(AskKind::Question),
        _ => None,
    }
}

fn turn_error_verdict(event_name: &str, error: Option<&str>) -> Option<TurnErrorClass> {
    match (event_name, error) {
        ("StopFailure", Some("rate_limit")) => Some(TurnErrorClass::PausedRateLimit),
        ("StopFailure", Some("server_error")) => Some(TurnErrorClass::PausedOverloaded),
        (
            "StopFailure",
            Some("authentication_failed" | "invalid_request" | "max_output_tokens"),
        ) => Some(TurnErrorClass::Failed),
        _ => None,
    }
}

/// A clean turn end. Inside a child session the shared subagent correlation
/// turns it into the child's stop under its recorded parent.
const TURN_COMPLETED: LifecycleSignal = LifecycleSignal::TurnEnded {
    errored: false,
    parked_on_background: false,
    turn_id: None,
};

fn lifecycle_signal(
    spec: &AgentSpec,
    event_name: &str,
    payload: &payloads::HookPayload,
) -> Option<LifecycleSignal> {
    let inside_child = payload.subagent_type.is_some();
    // `promptId` correlates a root turn's report with its start, because a
    // canceled turn's report can land after the next prompt. Child turns
    // resolve through subagent correlation, which carries no turn identity.
    let turn_id = || (!inside_child).then(|| payload.prompt_id.clone()).flatten();
    Some(match event_name {
        "SessionStart" => LifecycleSignal::Registered,
        "UserPromptSubmit" => LifecycleSignal::TurnStarted { turn_id: turn_id() },
        "PostToolUse" => {
            let tool = payload.tool_name.as_deref().and_then(non_empty_trimmed);
            LifecycleSignal::ToolUsed {
                effect: tool
                    .as_deref()
                    .map_or(ToolEffect::Observed, |tool| spec.tools.effect(tool)),
                name: tool,
                native_key: payload.tool_use_id.clone(),
                turn_id: None,
            }
        }
        "PostToolUseFailure" => LifecycleSignal::ToolUsed {
            effect: ToolEffect::Observed,
            name: payload.tool_name.as_deref().and_then(non_empty_trimmed),
            native_key: payload.tool_use_id.clone(),
            turn_id: None,
        },
        "Notification" => {
            let kind = notification_ask(payload)?;
            LifecycleSignal::AwaitingInput {
                extra_questions: 0,
                kind,
                ask_id: None,
                detail: payloads::notification_label(payload).map(ToOwned::to_owned),
                native_key: payload.prompt_id.clone(),
                granted_mode: (kind == AskKind::Permission)
                    .then(|| payload.granted_mode())
                    .flatten(),
                permission_tool: None,
                plan_excerpt: None,
            }
        }
        "Stop" => match payload.reason.as_deref() {
            Some("end_turn") => LifecycleSignal::TurnEnded {
                errored: false,
                parked_on_background: !inside_child && payload.has_pending_background_work(),
                turn_id: turn_id(),
            },
            Some(_) | None => return None,
        },
        "StopFailure" => LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: turn_id(),
        },
        // A child cannot rest idle, so its unfinished turn resolves the child:
        // failed when the runtime cut it off, settled when the user declined.
        "StopCancelled" if inside_child => LifecycleSignal::TurnEnded {
            errored: payload.cancelled_by.as_deref() != Some("user"),
            parked_on_background: false,
            turn_id: None,
        },
        "StopCancelled" => LifecycleSignal::TurnInterrupted { turn_id: turn_id() },
        "SubagentStart" => LifecycleSignal::SubagentStarted,
        "SubagentStop" => TURN_COMPLETED,
        "PreCompact" => LifecycleSignal::Compacting,
        "PostCompact" => LifecycleSignal::CompactionEnded {
            auto: match payload.source.as_deref() {
                Some("auto" | "automatic") => Some(true),
                Some("manual") => Some(false),
                _ => None,
            },
            failed: false,
            echo: false,
        },
        // A child's session end follows the turn report that already resolved
        // the child, and no child signal means "session closed".
        "SessionEnd" if inside_child => return None,
        "SessionEnd" => LifecycleSignal::Ended,
        _ => return None,
    })
}

fn grok_background_shells(
    payload: &payloads::HookPayload,
    now: Timestamp,
) -> Option<BackgroundShellReport> {
    let shells = payload
        .background_tasks
        .as_deref()?
        .iter()
        .filter(|task| task.is_pending())
        .filter_map(|task| task.as_shell(now))
        .collect();
    Some(BackgroundShellReport::Snapshot { shells })
}

fn canonical_event_name(raw: &str) -> String {
    let key = raw
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect::<String>();
    if let Some(event) = KNOWN_EVENTS.iter().find(|event| {
        event
            .chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .eq(key.chars())
    }) {
        return (*event).to_owned();
    }
    let mut output = String::new();
    let mut uppercase = true;
    for character in raw.trim().chars() {
        if !character.is_ascii_alphanumeric() {
            uppercase = true;
        } else if uppercase {
            output.extend(character.to_uppercase());
            uppercase = false;
        } else {
            output.push(character);
        }
    }
    output
}

fn resumed_session_id(cmdline: &str) -> Option<AgentSessionId> {
    let mut tokens = cmdline.split_whitespace();
    let program = Path::new(tokens.next()?).file_name()?.to_str()?;
    if program != "grok" || tokens.clone().any(|token| token == "--fork-session") {
        return None;
    }
    while let Some(token) = tokens.next() {
        let id = if matches!(token, "-r" | "--resume") {
            tokens.next()?
        } else if let Some(id) = token.strip_prefix("--resume=") {
            id
        } else {
            continue;
        };
        return uuid::Uuid::parse_str(id)
            .ok()
            .map(|_| AgentSessionId::from(id));
    }
    None
}

// Capabilities this agent has no behavior for; every method keeps its
// default from `agents::capabilities`.
impl crate::agents::capabilities::RuntimeControlCapability for GrokAdapter {}

#[cfg(test)]
mod tests;
