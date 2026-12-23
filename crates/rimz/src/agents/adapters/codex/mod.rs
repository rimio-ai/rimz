//! Codex hook adapter.
//!
//! Classifies `PermissionRequest` and blocking `PreToolUse` questions
//! (`request_user_input`) onto Waiting, plus the lifecycle events
//! (`SessionStart` registers idle, prompt/tool/compaction hooks advance their
//! typed root or child, `SubagentStop` returns the child to idle, and `Stop`
//! either raises a rollout-derived plan ask or completes the root turn);
//! neutral hook output is empty stdout.
//!
//! Owns hook install / uninstall through a non-destructive merge into
//! `$CODEX_HOME/config.toml` (`~/.codex` by default) using Codex's inline `[[hooks.Event]]` tables.
//!
//! Realtime details split across two sources. Usage (the context window, raw
//! token totals, token composition, and cost) is read from the rollout tail
//! through [`refresh_transcript_context`], because the Codex app-server exposes
//! token usage only on a live, subscribing `thread/resume` — never read-only.
//! The adapter emits raw tokens and the window, not a baked percentage; the
//! snapshot fold derives the gauge percentage from them.
//! The rollout head also feeds [`session_lineage`], which lets the sidebar reap a
//! superseded same-pane session after `/clear` / `/new` without confusing a fork
//! for a replacement.
//! The local session index supplies Codex's automatic thread name inline.
//! Remaining metadata Claude gets from its statusline (rate-limit windows,
//! model display name, thread preview, version) comes from the app-server
//! read-only methods, throttled by [`app_server_due`] and spawned out-of-band
//! by `rimz agents refresh-context`.

mod account;
mod app_server;
mod ask;
pub(in crate::agents) mod broker;
mod install;
mod local_sessions;
mod model_alias;
pub(in crate::agents) mod oauth_usage;
mod payloads;
mod process;
mod project_trust;
mod rollout;
mod session_index;
mod spend;
mod transcript;

#[cfg(test)]
pub(in crate::agents) use app_server::max_observe_duration;
#[cfg(any(test, feature = "testkit"))]
pub(in crate::agents) use install::trust_hook_config_for_test;

pub(crate) use crate::agents::capabilities::*;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use jiff::Timestamp;

use self::app_server::{AppServerObservation, CodexAppServer};
use self::app_server::{app_server_due, merge_app_server_context};
use self::payloads::{
    CodexChildIdentity, CodexCommon, CodexPermissionRequest, CodexPostCompact, CodexPostToolUse,
    CodexPreCompact, CodexPreToolUse, CodexSessionStart, CodexStop, CodexSubagentStart,
    CodexSubagentStop, CodexUserPromptSubmit,
};
use self::process::{codex_daemon_pids, codex_resumed_session_id_from_cmdline};
use self::rollout::{CodexRolloutHeader, parse_messages, read_rollout_header};
use self::transcript::{
    CodexReading, RestingTurnOutcome, TranscriptScanNeed, TranscriptUsage, configured_model,
    configured_reasoning_effort, find_session_transcript, infer_turn_death_from_spent_window,
    payload_reasoning_effort, refine_turn_death_from_frame, refresh_transcript_context,
    scan_transcript_tail, session_lineage, turn_death_needs_pane_confirmation,
};
use super::AskKind;
use super::context::AgentContext;
use super::context::reading::{ChannelReadingShape, ContextReadingShape};
use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, ConcernCoverage, CoverageAnnotations,
    DecoderObservations, HookContextReply, HookCoverage, HookInstallSupport, LifecycleAnnotations,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanCapacities, PlanCapacity, PlanLabel,
    RealtimeCostReconciliation, RemoteControlCapability, RequestStartRecord, ThreadKey,
    ToolClassification, TurnLifecycleReadiness, UserCoverage,
};
use super::hook_types::{HookEventSpec, SessionSource, decode_catalog_hook};
use super::lifecycle::{LifecycleSignal, ToolEffect};
use super::observation::{AgentUsageSummary, SessionOrigin};
use super::pricing::PriceBook;
use super::{
    AccountUsageSnapshot, AgentLifecycleObservation, AgentTurnError, AnswerActions, FieldPatch,
    HookOutput, HookRouting, LifecycleRefreshCtx, LocalContextRefresh, LocalContextRefreshCtx,
    RefreshSpawn, RefreshTrigger, Result, RootIdentity, SanitizedPrompt, SessionContextInput,
    SessionContextRefresh, SubagentIdentity, TranscriptMessage, non_empty_trimmed,
    optional_payload_string, read_transcript_tail, resolve_root_identity,
    resolve_subagent_identity, sanitize_user_prompt, stop_payload_errored,
};
use crate::agents::payload::decode_or_default;

/// Per-hook timeout written into the Codex config (seconds). Hooks append
/// ingress and nudge the elected drainer; reply-bearing hooks wait within
/// this budget.
///
/// This timeout and the installed handler fields are frozen by the hook-hash golden.
const CODEX_HOOK_TIMEOUT_SECS: i64 = 2;

/// Marker RimZ sets on every `codex app-server` it spawns for read-only
/// enrichment (the cold-spawn in [`app_server`] and the warm [`broker`]). Such a
/// server is not a user session, yet Codex still fires its configured lifecycle
/// hooks (e.g. `SessionStart`) when it starts. Those hook children inherit this
/// marker, and `rimz hooks feed` no-ops on it — which breaks the
/// `refresh-context → cold-spawn app-server → SessionStart hook →
/// context_refresh_spawn → refresh-context` recursion that would otherwise
/// spawn unboundedly. Empty value means unset.
const ENV_INTERNAL_APP_SERVER: &str = "RIMZ_CODEX_INTERNAL_APP_SERVER";

/// True when the current process was spawned as a RimZ-internal enrichment
/// `codex app-server` (the [`ENV_INTERNAL_APP_SERVER`] marker is present and
/// non-empty). The hook entrypoint reads this to suppress re-entrant feeds.
fn spawned_as_internal_app_server() -> bool {
    crate::utils::env::var_os(ENV_INTERNAL_APP_SERVER).is_some_and(|value| !value.is_empty())
}

/// Everything `const` about Codex, in one place. See [`AgentSpec`] for
/// the spec-vs-trait split.
static CODEX_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Switch {
        flag: "-c skills.config",
        effect: "hidden",
        key: host_skill_key,
        render: render_host_skills,
    },
    kind: "codex",
    aliases: &[],
    display_name: "Codex",
    brand: Brand {
        emblem: None,
        color: 38,
        color_rgb: (0x2f, 0xb1, 0xd1),
    },
    plan_label: PlanLabel::NamedTiers {
        prefix: "ChatGPT",
        tiers: &[
            ("prolite", "Pro 100"),
            ("pro", "Pro 200"),
            ("promax", "Pro 500"),
        ],
    },
    plan_capacities: Some(PlanCapacities {
        unit: "chatgpt_plus_week_percent",
        plans: &[
            PlanCapacity {
                key: "plus",
                tiers: &["plus"],
                units: 100,
            },
            PlanCapacity {
                key: "team_standard",
                tiers: &["team", "business_standard"],
                units: 100,
            },
            PlanCapacity {
                key: "team_premium",
                tiers: &["premium", "self_serve_business_prolite", "business_premium"],
                units: 1000,
            },
            PlanCapacity {
                key: "pro_100",
                tiers: &["prolite"],
                units: 1000,
            },
            PlanCapacity {
                key: "pro_200",
                tiers: &["pro"],
                units: 2000,
            },
            PlanCapacity {
                key: "pro_500",
                tiers: &["promax"],
                units: 5000,
            },
        ],
    }),
    expected_windows: &["5h", "7d"],
    tools: ToolClassification {
        input_key: Some("tool_input"),
        mutating: &[
            "Bash",
            "shell",
            "apply_patch",
            "exec_command",
            "local_shell",
        ],
        editing: &["apply_patch"],
        // Codex's native blocking question tool is `request_user_input`.
        // Local rollout corpus on 2026-06-14 (Codex 0.139.0) contained 37
        // real function calls with this name and no `AskUserQuestion` or
        // `ExitPlanMode` calls.
        blocking: &[("request_user_input", AskKind::Question)],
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
        hook_context: Some(HookContextReply::HookSpecificOutput { event_name: true }),
        prompt_context: true,
        native_ask_ui: true,
        permission_before_auto_review: true,
        transcript_tail_context: true,
        context_lags_compaction: false,
        lifecycle_reports_fill: true,
        // Codex has no background-task parking.
        // Codex fires no `SessionStart` on a plain CLI launch — it rides the
        // first `UserPromptSubmit`. Managed panes run embedded (--no-daemon);
        // a user-run `codex` may still be daemon-routed and arrive unstamped.
        // The sidebar binds an instance to its pane by cwd before a session
        // binds and renders a wired-but-unprompted pane as an idle agent.
        registers_lazily: true,
        reports_start_on_resume: false,
        local_session_discovery: LocalSessionDiscovery::PerPane,
        daemon_hooked_sessions: true,
        transcript_origin_override: true,
        direct_account_usage: true,
        same_pane_session: super::SamePaneSessionPolicy::KeepPrimary,
        remote_control: RemoteControlCapability {
            pane_sessions: false,
            background_sessions: true,
        },
        request_start_record: RequestStartRecord::Unrecorded,
        allows_scenario_set_model: true,
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: true,
            permission_tool: true,
            plan_body: true,
            plan_approval_ask: true,
            question_ask: true,
            queued_questions: true,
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
    coverage: CODEX_COVERAGE,
    user_coverage: CODEX_USER_COVERAGE,
    lifecycle_hooks: CODEX_LIFECYCLE_HOOKS,
    default_context_window: None,
    // Codex owns its native default; do not pin launches or guess idle identity.
    default_model: None,
    // Codex commonly runs as a `node` bundle, so PID attribution accepts the
    // launcher process name beside its own.
    process_names: &["codex", "node"],
    bin_names: &["codex"],
    bin_identity: None,
    extra_bin_dirs: &[],
    // Codex logs one rollout file per session.
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        long_cache_env: None,
        no_session_flags: &[],
        picker: Some(&[
            "codex",
            "resume",
            "--no-daemon",
            "-c",
            "tui.question_esc_back=false",
        ]),
        definitions: DEFINITIONS,
        program: Some("codex"),
        fixed_args: &["--no-daemon", "-c", "tui.question_esc_back=false"],
        prompt: super::PromptStyle::PositionalAfterDoubleDash,
        resume: Some(super::SessionCommand {
            before_id: &["codex", "resume"],
            after_id: &["--no-daemon", "-c", "tui.question_esc_back=false"],
        }),
        // `codex resume <SESSION_ID> [PROMPT]` submits the prompt as a user turn once the
        // resumed session has attached and replayed its history.
        resume_prompt: super::PromptStyle::PositionalAfterDoubleDash,
        fork: Some(super::SessionCommand {
            before_id: &["codex", "fork"],
            after_id: &["--no-daemon", "-c", "tui.question_esc_back=false"],
        }),
        restores_session_model: false,
        model_session_step: false,
        model_dependent_flags: &[],
        permission: super::LaunchPermissionArgs {
            ask: &[
                "--ask-for-approval",
                "on-request",
                "-c",
                r#"approvals_reviewer="user""#,
            ],
            auto: &[
                "--ask-for-approval",
                "on-request",
                "-c",
                r#"approvals_reviewer="auto_review""#,
            ],
            yolo: &["--dangerously-bypass-approvals-and-sandbox"],
            plan: &[],
            default: Some(crate::agents::PermissionMode::Auto),
            // Every spelling of the approval flags in rust-v0.163.0
            // `codex-rs/tui/src/cli.rs` and `codex-rs/utils/cli/src/shared_options.rs`,
            // clap aliases included.
            flags: &[
                "--ask-for-approval",
                "-a",
                "--dangerously-bypass-approvals-and-sandbox",
                "--yolo",
                "--approve-for-me",
                "--not-so-yolo",
            ],
            config_keys: &["approvals_reviewer", "approval_policy"],
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: None,
        presets: super::PresetMatchers {
            // On is Code Mode Only: shell and apply_patch nest under `exec`, which
            // stays top-level with `wait` and `request_user_input`. Off sets both
            // features, so it wins over either saved in `config.toml`. A model whose
            // catalog entry carries a `tool_mode` ignores both.
            code_mode: super::CodeModeSwitch::Args {
                on: &["-c", "features.code_mode_only=true"],
                off: &[
                    "-c",
                    "features.code_mode=false",
                    "-c",
                    "features.code_mode_only=false",
                ],
            },
            auto_compact: Some(super::StaticPresetMatcher::ConfigKey {
                flags: &["-c", "--config"],
                key: "model_auto_compact_token_limit",
            }),
            model: Some(super::StaticPresetMatcher::Flag(&["--model", "-m"])),
            effort: Some(super::StaticPresetMatcher::ConfigKey {
                flags: &["-c", "--config"],
                key: "model_reasoning_effort",
            }),
            system_prompt_file: Some(super::StaticPresetMatcher::ConfigKey {
                flags: &["-c", "--config"],
                key: "model_instructions_file",
            }),
            // Core keeps the tier only with feature `fast_mode` on, and a user
            // config may switch the feature off. Off selects the standard tier over a
            // `service_tier` that `/fast` saved in `config.toml`.
            fast: super::FastSwitch::Args {
                on: &["-c", "service_tier=fast", "-c", "features.fast_mode=true"],
                off: &["-c", "service_tier=default"],
            },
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
                crate::pane::keys::NamedKey::Tab,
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

const CODEX_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "SessionStart/UserPromptSubmit/Stop/Interrupt",
    },
    permission: ConcernCoverage::Wired {
        via: "PermissionRequest",
    },
    plan_approval: ConcernCoverage::Wired {
        via: "Stop + same-turn rollout Plan item",
    },
    user_question: ConcernCoverage::Wired {
        via: "PreToolUse:request_user_input + PostToolUse:request_user_input_async",
    },
    answer: ConcernCoverage::Wired {
        via: "blocking pane keystrokes; async questions surface for answers in the pane",
    },
    compaction: ConcernCoverage::Wired {
        via: "PreCompact/PostCompact/SessionStart:compact",
    },
    subagents: ConcernCoverage::Wired {
        via: "all child-identified lifecycle hooks + child rollout enrichment",
    },
    launch_reminders: ConcernCoverage::Wired {
        via: "-c developer_instructions",
    },
    background_parking: ConcernCoverage::Unsupported {
        reason: "no background-task parking",
    },
    background_shells: ConcernCoverage::Unsupported {
        reason: "Stop carries no task list",
    },
    session_end: ConcernCoverage::Partial {
        via: "pane liveness + rollup reaper",
        gap: "SessionEnd hook left unwired (fires on idle unload); cleared on a snapshot tick, not at session exit",
    },
    idle_notification: ConcernCoverage::Partial {
        via: "turn-end + request_user_input + stall window",
        gap: "no idle Notification hook; no idle-timeout nudge",
    },
    context_usage: ConcernCoverage::Wired {
        via: "rollout tail",
    },
    realtime_cost: ConcernCoverage::Wired {
        via: "rollout tail",
    },
    rich_context: ConcernCoverage::Wired {
        via: "session index + app-server",
    },
    hook_install: ConcernCoverage::Wired {
        via: "$CODEX_HOME/config.toml (~/.codex by default)",
    },
    account_spend: ConcernCoverage::Wired {
        via: "app-server/OAuth usage/rollouts",
    },
    tool_stats: ConcernCoverage::Partial {
        via: "hook tool names + rollout response items",
        gap: "live hooks miss web-search and other non-hooked calls",
    },
    remote_control: ConcernCoverage::Wired { via: "background" },
};

const CODEX_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "the card opens at startup, follows every turn, and clears once the session is gone",
    },
    live: CapabilityLevel::Full {
        note: "the live thread keeps context fill, the token split, and the dollar current mid-turn",
    },
    history: CapabilityLevel::Full {
        note: "active and archived threads read end to end, each turn priced for stats",
    },
    account: CapabilityLevel::Full {
        note: "plan plus both rate-limit windows with their fill, reset, and credit balance",
    },
    ask: CapabilityLevel::Full {
        note: "blocking prompts surface; async questions surface and are answered in the pane",
    },
    subagents: CapabilityLevel::Full {
        note: "child threads nest under the parent as they start, with name, role, model, and tokens",
    },
};

const CODEX_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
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
    ended: HookCoverage::Derived {
        via: "pane liveness + rollup reaper",
        gap: "SessionEnd hook left unwired (fires on idle unload); cleared on a snapshot tick, not at session exit",
    },
    lost: HookCoverage::Derived {
        via: "rimz exec wrapper",
        gap: "native hooks do not report mux-session death",
    },
};

/// Installed events and classification policy — the single source of truth for
/// which Codex events RimZ wires and with which matcher, mirroring the Claude
/// adapter's catalog. `SessionStart` filters to its
/// lifecycle subtypes; the per-call hooks match everything (`.*`); the
/// turn-boundary events (`UserPromptSubmit`, `Stop`, `Interrupt`) carry no matcher.
/// `UserPromptSubmit` is state signal — it moves the root agent to running and
/// carries the task. The broad `PreToolUse`/`PostToolUse` hooks fire on every
/// tool call; they keep the sidebar's enrichment current, with their payload
/// content gated by `[privacy] payload_mode`.
const CODEX_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle(
        "SessionStart",
        r#"{"session_id":"sess-1","source":"startup"}"#,
    )
    .with_matcher("startup|resume|clear|compact")
    .progress(),
    HookEventSpec::lifecycle(
        "UserPromptSubmit",
        r#"{"session_id":"sess-1","prompt":"fix auth"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "SubagentStart",
        r#"{"session_id":"sess-parent","agent_id":"child-thread-1","agent_type":"review"}"#,
    )
    .with_matcher(".*")
    .progress(),
    HookEventSpec::lifecycle(
        "SubagentStop",
        r#"{"session_id":"sess-parent","agent_id":"child-thread-1","agent_type":"review"}"#,
    )
    .with_matcher(".*")
    .progress(),
    HookEventSpec::lifecycle("Stop", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle("Interrupt", r#"{"session_id":"sess-1","turn_id":"turn-1"}"#)
        .progress()
        .optional_for_preflight(),
    HookEventSpec::blocking(
        "PermissionRequest",
        r#"{"session_id":"sess-1","tool_name":"shell"}"#,
        AskKind::Permission,
    )
    .with_matcher(".*")
    .synchronous(),
    HookEventSpec::lifecycle(
        "PreToolUse",
        r#"{"session_id":"sess-1","tool_name":"shell"}"#,
    )
    .with_matcher(".*"),
    HookEventSpec::lifecycle(
        "PostToolUse",
        r#"{"session_id":"sess-1","tool_name":"apply_patch"}"#,
    )
    .with_matcher(".*")
    .progress(),
    HookEventSpec::lifecycle(
        "PreCompact",
        r#"{"session_id":"sess-1","trigger":"manual"}"#,
    )
    .with_matcher(".*"),
    HookEventSpec::lifecycle(
        "PostCompact",
        r#"{"session_id":"sess-1","trigger":"manual"}"#,
    )
    .with_matcher(".*"),
];

/// Legacy config block written by older RimZ builds. Codex ignores this block;
/// uninstall still removes it so users can clean up stale config.
const RIMZ_BLOCK: &str = "rimz";
const HOOKS_TABLE: &str = "hooks";

/// The exact command every rimz-managed Codex hook runs. Identical across all
/// events — the helper reads the event from the stdin payload's
/// `hook_event_name`, so no `--event` flag is needed.
const RIMZ_HOOK_COMMAND: &str = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source codex";

/// Stable substring identifying a rimz-owned hook command across every form an
/// older build may have written (with `--event`, without `exec`). Used to
/// reclaim legacy entries on install and uninstall, so duplicates never
/// accumulate.
const RIMZ_HOOK_MARKER: &str = "rimz hooks feed --source codex";

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct CodexAdapter;

fn project_permission_layers(
    cwd: &Path,
    main_root: Option<&Path>,
    config_home: Option<&Path>,
    base: &toml::Table,
    profile: &toml::Table,
    markers: Option<toml::Value>,
) -> Vec<toml::Table> {
    let default_markers = vec![toml::Value::String(".git".into())];
    let markers = markers
        .as_ref()
        .and_then(toml::Value::as_array)
        .unwrap_or(&default_markers);
    let root = cwd
        .ancestors()
        .find(|dir| {
            markers
                .iter()
                .filter_map(toml::Value::as_str)
                .any(|marker| {
                    let path = dir.join(marker);
                    path.exists()
                        && (marker != ".git" || !path.is_dir() || path.join("HEAD").exists())
                })
        })
        .unwrap_or(cwd);
    // Codex skips a `.git` folder without `HEAD` here too, such as the empty stub a killed Codex
    // sandbox leaves behind; a `.git` file (a linked worktree) still counts.
    let main_root = main_root.or_else(|| {
        cwd.ancestors().find(|dir| {
            let git = dir.join(".git");
            git.exists() && (!git.is_dir() || git.join("HEAD").exists())
        })
    });
    let mut dirs = cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(root))
        .collect::<Vec<_>>();
    dirs.reverse();
    let mut layers = Vec::new();
    for dir in dirs {
        let trust = [Some(dir), Some(root), main_root]
            .into_iter()
            .flatten()
            .find_map(|candidate| {
                let canonical = candidate.canonicalize().ok();
                canonical
                    .as_deref()
                    .into_iter()
                    .chain([candidate])
                    .find_map(|key| {
                        [profile, base].into_iter().find_map(|config| {
                            config
                                .get("projects")?
                                .get(key.to_string_lossy().as_ref())?
                                .get("trust_level")?
                                .as_str()
                        })
                    })
            });
        let home = dir.join(".codex");
        if trust != Some("trusted")
            || config_home.is_some_and(|config_home| {
                home == config_home
                    || home
                        .canonicalize()
                        .ok()
                        .zip(config_home.canonicalize().ok())
                        .is_some_and(|(home, config_home)| home == config_home)
            })
        {
            continue;
        }
        if let Ok(config) = install::read_existing_table(&home.join("config.toml")) {
            layers.push(config);
        }
    }
    layers
}

const DEFINITIONS: crate::agents::definition::DefinitionSpec =
    crate::agents::definition::DefinitionSpec {
        variants: &[],
        runs_other_providers_models: false,
        home_series: Some("GPT"),
        line_names: &["Sol", "Terra", "Luna", "Astra"],
        effort: Some("xhigh"),
        models: &[
            crate::agents::definition::DefinitionModel {
                name: "astra",
                id: "gpt-6-astra",
                effort: None,
                max_effort: None,
                takes_effort: true,
                display_tier: None,
            },
            crate::agents::definition::DefinitionModel {
                name: "sol",
                id: "gpt-6-sol",
                effort: None,
                max_effort: None,
                takes_effort: true,
                display_tier: None,
            },
            crate::agents::definition::DefinitionModel {
                name: "luna",
                id: "gpt-6-luna",
                effort: None,
                max_effort: None,
                takes_effort: true,
                display_tier: None,
            },
            crate::agents::definition::DefinitionModel {
                name: "terra",
                id: "gpt-5.6-terra",
                effort: None,
                max_effort: None,
                takes_effort: true,
                display_tier: Some(crate::config::tiers::ModelTier::Junior),
            },
        ],
        prefixes: &["gpt-"],
        foreign_prefixes: &[],
        tools: crate::agents::definition::DefinitionTools::Required(render_definition_tools),
        prompt_appends: false,
        dynamic_aliases: true,
    };

fn host_skill_key(
    skill: &crate::agents::skills::SkillDir,
) -> std::result::Result<
    crate::agents::skills::ProviderSkillKey,
    crate::agents::skills::LaunchSettingsErr,
> {
    use crate::agents::skills::{LaunchSettingsErr, ProviderSkillKey};
    let path = skill.source.join("SKILL.md");
    let text = std::fs::read_to_string(&path).map_err(|error| LaunchSettingsErr::Settings {
        path: path.clone(),
        reason: error.to_string(),
    })?;
    #[derive(serde::Deserialize)]
    struct Metadata {
        name: Option<String>,
    }
    // Frontmatter Codex cannot read leaves the skill unloadable there, so the
    // directory name is a harmless key rather than a reason to refuse.
    let name = crate::config::definitions::frontmatter::split(&path, &text)
        .ok()
        .and_then(|(yaml, _)| serde_saphyr::from_str::<Option<Metadata>>(yaml).ok())
        .flatten()
        .and_then(|metadata| metadata.name)
        .filter(|name| !name.trim().is_empty());
    Ok(ProviderSkillKey::new(
        name.unwrap_or_else(|| skill.name.clone()),
    ))
}

fn render_host_skills(
    keys: &[crate::agents::skills::ProviderSkillKey],
    _cwd: &Path,
    _artifact_dir: &Path,
    args: &mut Vec<String>,
) -> std::result::Result<
    Option<crate::agents::skills::LaunchSettingsArtifact>,
    crate::agents::skills::LaunchSettingsErr,
> {
    crate::agents::PresetArgMatcher::ConfigKey {
        flags: vec!["-c".into(), "--config".into()],
        key: "skills.config".into(),
    }
    .remove_occurrences(args);
    let entries = keys
        .iter()
        .map(|key| {
            format!(
                "{{name={},enabled=false}}",
                toml::Value::String(key.as_str().to_owned())
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    args.extend(["-c".into(), format!("skills.config=[{entries}]")]);
    Ok(None)
}

fn render_definition_tools(
    tools: &crate::agents::ToolSet,
    _extra: &[&str],
) -> std::result::Result<Vec<String>, crate::agents::ToolErr> {
    let bash = tools.has("Bash");
    let agent = tools.has("Agent");
    let ask = tools.has("AskUserQuestion");
    let flags = [
        ("agents.enabled", agent),
        ("features.goals", false),
        ("features.multi_agent_v2", agent),
        ("features.shell_snapshot", bash),
        ("features.shell_tool", bash),
        ("features.skill_mcp_dependency_install", false),
        ("features.tool_call_mcp_elicitation", false),
        ("features.browser_use", false),
        ("features.browser_use_external", false),
        ("features.computer_use", false),
        ("features.in_app_browser", false),
        ("features.image_generation", false),
        ("features.tool_suggest", false),
        ("features.memories", false),
        ("features.default_mode_request_user_input", ask),
        ("tools.experimental_request_user_input.enabled", ask),
        ("skills.include_instructions", tools.has("Skill")),
    ];
    let web = if tools.has("WebSearch") || tools.has("WebFetch") {
        "cached"
    } else {
        "disabled"
    };
    let mut args = vec![
        "--strict-config".to_owned(),
        "-c".to_owned(),
        format!("web_search=\"{web}\""),
    ];
    for (key, value) in flags {
        args.extend(["-c".to_owned(), format!("{key}={value}")]);
    }
    Ok(args)
}

fn hook_ingress_decision(
    pid: Option<u32>,
    internal_app_server: bool,
    daemon_owned: bool,
) -> super::HookIngressDecision {
    if internal_app_server {
        return super::HookIngressDecision::Ignore(
            super::HookIngressIgnoreReason::CodexInternalAppServer,
        );
    }
    let kind = if daemon_owned {
        crate::pane::RuntimeOwnerKind::Daemon
    } else {
        crate::pane::RuntimeOwnerKind::Agent
    };
    super::HookIngressDecision::Accept(super::HookIngressOwner { pid, kind })
}

impl crate::agents::capabilities::CoreCapability for CodexAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &CODEX_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        use super::{AgentHookClass, ClassificationSample};

        let mut samples = super::hook_types::catalog_classification_corpus(CODEX_HOOKS);
        samples.extend([ClassificationSample::new(
            "PreToolUse",
            serde_json::json!({ "session_id": "sess-1", "tool_name": "request_user_input" }),
            AgentHookClass::AwaitingUser,
            Some(AskKind::Question),
        )]);
        super::AdapterConformance {
            classification: samples,
            spend: Some(super::SpendFixture {
                session_id: "sess-1",
                file_name: "rollout-2026-06-02T10-00-00-sess-1.jsonl",
                body: super::SpendFixtureBody::Jsonl(
                    r#"{"timestamp":"2026-06-02T10:00:00.000Z","model":"gpt-5","usage":{"input_tokens":100,"output_tokens":50}}"#,
                ),
            }),
            derived_ask: Some(super::DerivedAskFixture {
                event_name: "Stop",
                payload: serde_json::json!({
                    "session_id": "sess-plan",
                    "turn_id": "turn-plan",
                    "last_assistant_message": "Codex says:"
                }),
                transcript_file_name: "rollout-plan.jsonl",
                transcript_body: concat!(
                    r##"{"timestamp":"2026-07-13T10:00:00Z","type":"turn_context","payload":{"turn_id":"turn-plan","collaboration_mode":{"mode":"plan"}}}"##,
                    "\n",
                    r##"{"timestamp":"2026-07-13T10:00:01Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"turn-plan","item":{"type":"Plan","id":"turn-plan-plan","text":"# Plan\n\nShip it."}}}"##,
                    "\n",
                    r##"{"timestamp":"2026-07-13T10:00:02Z","type":"event_msg","payload":{"type":"agent_message","message":"Codex says:"}}"##,
                    "\n",
                ),
                expected_kind: AskKind::PlanApproval,
            }),
            context_model: vec![
                super::ContextModelFixture {
                    effort: "xhigh",
                    producer: super::ContextModelProducer::Local {
                        agent_id: "sess-1",
                        files: vec![(
                            "rollout-2026-06-02T10-00-00-sess-1.jsonl",
                            concat!(
                                r#"{"type":"session_meta","payload":{"id":"sess-1"}}"#,
                                "\n",
                                r#"{"type":"turn_context","payload":{"model":"gpt-5.5","effort":"xhigh"}}"#,
                                "\n",
                                r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"output_tokens":20,"total_tokens":1020},"model_context_window":258400}}}"#,
                                "\n",
                            ),
                        )],
                        home_env: &["CODEX_HOME"],
                    },
                },
                super::ContextModelFixture {
                    effort: "xhigh",
                    producer: super::ContextModelProducer::Hook {
                        event_name: "SessionStart",
                        payload: serde_json::json!({
                            "session_id": "sess-1",
                            "source": "startup",
                            "model": "gpt-5.5",
                            "reasoning_effort": "xhigh"
                        }),
                    },
                },
            ],
            local_session: Some(local_sessions::fixture_observation()),
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::HookCapability for CodexAdapter {
    fn hook_env_keys(&self) -> &'static [&'static str] {
        &["CODEX_SQLITE_HOME"]
    }

    fn hook_ingress(&self, pid: Option<u32>) -> super::HookIngressDecision {
        hook_ingress_decision(
            pid,
            spawned_as_internal_app_server(),
            pid.is_some_and(process::pid_is_codex_daemon),
        )
    }

    fn waits_for_hook_reply(&self, event_name: &str) -> bool {
        event_name == "UserPromptSubmit"
    }

    fn attach_prompt_context(&self, decoded: &mut HookOutput, text: &str) -> bool {
        if decoded.event_name() != "UserPromptSubmit" {
            return false;
        }
        decoded.merge_reply_object([(
            "hookSpecificOutput".to_owned(),
            serde_json::json!({"hookEventName": "UserPromptSubmit", "additionalContext": text}),
        )]);
        true
    }

    fn queued_hook_payload(&self, event_name: &str, payload: &Value) -> Option<Value> {
        crate::agents::payload::queued_post_tool_use(
            event_name,
            payload,
            payloads::read_tool_response,
        )
    }

    fn may_start_side_conversation(&self, event_name: &str, payload: &Value) -> bool {
        event_name == "SessionStart"
            && CodexHook::parse(event_name, payload).is_side_conversation_start()
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let hook = CodexHook::parse(event_name, payload);
        let ask_kind = match &hook {
            CodexHook::PermissionRequest(_) => Some(AskKind::Permission),
            CodexHook::PreToolUse(request) => {
                self.spec().blocking_tool_kind(request.tool_name.as_deref())
            }
            _ => None,
        };
        let mut decoded = decode_catalog_hook(CODEX_HOOKS, event_name, ask_kind);
        decoded.set_routing(
            HookRouting::split(
                optional_payload_string(payload, &["agent_id", "session_id"]).map(Into::into),
                optional_payload_string(payload, &["session_id", "agent_id"]).map(Into::into),
            )
            .with_worktree(optional_payload_string(payload, &["worktree_path", "cwd"]))
            .with_server_url(optional_payload_string(payload, &["server_url"])),
        );
        decoded.set_native_answers(match &hook {
            CodexHook::PostToolUse(parsed) => match (
                parsed.tool_name.as_deref(),
                parsed.tool_input.as_ref(),
                parsed.tool_response.as_ref(),
            ) {
                (Some(name), Some(input), Some(response)) => {
                    ask::answer_detail(name, input, response)
                }
                _ => None,
            },
            CodexHook::UserPromptSubmit(parsed) => parsed
                .prompt
                .as_deref()
                .and_then(ask::submitted_prompt_answer),
            _ => None,
        });
        let child_id = hook.distinct_child_id();
        let turn_id = optional_payload_string(payload, &["turn_id"]);
        let need = match (&hook, turn_id.as_deref()) {
            (CodexHook::Stop(_), Some(turn_id)) => TranscriptScanNeed::StoppedTurn(turn_id),
            (CodexHook::Stop(_) | CodexHook::SubagentStop(_), _) => {
                TranscriptScanNeed::UsageAndOutcome
            }
            _ => TranscriptScanNeed::UsageOnly,
        };
        let transcript = codex_transcript_observation(payload, child_id, need, login_env);
        let questions = match &hook {
            CodexHook::PreToolUse(parsed) => parsed
                .tool_name
                .as_deref()
                .zip(parsed.tool_input.as_ref())
                .and_then(|(name, input)| ask::question_detail(name, input))
                .unwrap_or_default(),
            CodexHook::Stop(_) => transcript
                .plan_proposed
                .as_ref()
                .and_then(|plan| ask::plan_question(&plan.text))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        decoded.set_ask(questions, None);
        if matches!(hook, CodexHook::Stop(_)) {
            decoded.set_plan_body(
                transcript
                    .plan_proposed
                    .as_ref()
                    .map(|plan| plan.text.clone()),
            );
        }
        if ask_kind.is_none()
            && let CodexHook::PreToolUse(pre) = &hook
        {
            let cwd = decoded.routing().worktree_path().map(str::to_owned);
            decoded.set_tool_start(crate::agent_activity::ToolUse::from_parts(
                pre.tool_name.as_deref(),
                pre.tool_input.as_ref(),
                cwd.as_deref(),
            ));
        }
        decoded.set_turn_error(transcript.turn_error.clone());
        decoded.set_final_message(match &hook {
            CodexHook::Stop(stop) => stop
                .last_assistant_message
                .as_deref()
                .and_then(non_empty_trimmed),
            _ => None,
        });
        let signal = map_codex_lifecycle_signal(
            self.spec(),
            payload,
            &hook,
            transcript.turn_error.as_ref(),
            transcript.plan_proposed.is_some(),
        );
        if let Some(signal) = signal
            && let Some((agent_id, parent_agent_id)) =
                resolve_codex_observation_identity(self.spec().kind, event_name, payload, &hook)
        {
            let root_identity_event = parent_agent_id.is_none()
                && matches!(
                    signal,
                    LifecycleSignal::Registered | LifecycleSignal::TurnStarted { .. }
                );
            let compact_continuation = parent_agent_id.is_none()
                && matches!(&hook, CodexHook::SessionStart(start) if start.source == SessionSource::Compact);
            let mut observation = build_codex_observation(
                payload,
                &hook,
                signal,
                agent_id,
                parent_agent_id,
                transcript,
                login_env,
            );
            if (root_identity_event || compact_continuation)
                && let Some(agent_id) = observation.agent_id.as_ref()
            {
                // Only an ephemeral fork starts with a null payload path; a
                // persistent fork's path may still be flushing, so it also
                // needs the payload null before it is quarantined for good.
                let is_side =
                    observation.transcript_path.is_none() && hook.is_side_conversation_start();
                let lineage = (!is_side || compact_continuation)
                    .then(|| {
                        session_lineage(
                            observation.transcript_path.as_deref().map(Path::new),
                            agent_id.as_str(),
                            login_env,
                        )
                    })
                    .flatten();
                observation.origin = if is_side {
                    Some(SessionOrigin::SideConversation)
                } else {
                    lineage.as_ref().map(|(origin, _)| *origin)
                };
                if compact_continuation {
                    observation.compacted_from = lineage.and_then(|(_, forked_from)| forked_from);
                }
            }
            decoded.attach_lifecycle(observation);
        }
        Ok(decoded)
    }

    fn answer_actions(&self) -> AnswerActions {
        ask::ANSWER_ACTIONS
    }
}

impl crate::agents::capabilities::InstallationCapability for CodexAdapter {
    fn hook_trust_choice(&self) -> Option<&'static str> {
        Some("choose \"Trust all and continue\"")
    }

    fn adopt_shared_file(
        &self,
        name: &str,
        existing: &Path,
        target: &Path,
    ) -> Result<Option<String>> {
        if name != "config.toml" {
            return Ok(None);
        }
        install::adopt_config(existing, target)
    }

    fn folder_trust(
        &self,
        cwd: &Path,
        repo_root: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<crate::agents::FolderTrust> {
        let linked = crate::worktree::linked_worktree(cwd);
        let repo_root = repo_root.or(linked.as_ref().map(|linked| linked.primary.as_path()));
        Some(match install::codex_config_path(login_env) {
            Ok(config) => project_trust::trust_gap_at(&config, cwd, repo_root),
            Err(err) => crate::agents::FolderTrust::Undecided(crate::agents::FolderTrustGap {
                path: PathBuf::new(),
                key: repo_root
                    .unwrap_or(cwd)
                    .canonicalize()
                    .unwrap_or_else(|_| repo_root.unwrap_or(cwd).to_path_buf()),
                grant: Err(format!(
                    "set CODEX_HOME to the Codex config directory: {err}"
                )),
            }),
        })
    }

    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&install::MANAGED_INTEGRATION)
    }
}

const SQLITE_HOME_ENV: &str = "CODEX_SQLITE_HOME";

/// Give a Codex child the account it runs for: its home, its shared database
/// home when configured, and `HOME` when supplied in `login_env`, scrubbing any
/// inherited `CODEX_HOME` or `CODEX_SQLITE_HOME` first.
fn forward_login_env(command: &mut std::process::Command, login_env: &BTreeMap<String, String>) {
    command
        .env_remove("CODEX_HOME")
        .env_remove(SQLITE_HOME_ENV)
        .envs(login_env.iter().filter(|(key, value)| {
            !value.is_empty() && matches!(key.as_str(), "CODEX_HOME" | SQLITE_HOME_ENV | "HOME")
        }));
}

const MIN_MANAGED_LAUNCH: super::version::CliVersion = super::version::CliVersion::new(0, 163, 0);

/// The account's `config.toml` and the profile file `--profile` selects, each
/// read as a table; a missing file reads as empty.
struct AccountConfig {
    path: Option<PathBuf>,
    base: Result<toml::Table>,
    profile: Result<toml::Table>,
}

impl AccountConfig {
    fn read(extra_args: &[String], login_env: &BTreeMap<String, String>) -> Self {
        let path = install::codex_config_path(login_env).ok();
        let profile = selected_profile(extra_args)
            .and_then(|name| Some(path.as_ref()?.parent()?.join(format!("{name}.config.toml"))));
        let read = |path: Option<&Path>| {
            path.map_or_else(|| Ok(toml::Table::new()), install::read_existing_table)
        };
        Self {
            base: read(path.as_deref()),
            profile: read(profile.as_deref()),
            path,
        }
    }
}

/// The profile a Codex argv selects, the last one winning: `--profile NAME`,
/// `--profile=NAME`, `-p NAME`, or the attached `-pNAME`.
fn selected_profile(extra_args: &[String]) -> Option<&str> {
    let mut selected = None;
    let mut args = extra_args.iter();
    while let Some(arg) = args.next() {
        selected = match arg.as_str() {
            "--" => break,
            "--profile" | "-p" => args.next().map(String::as_str),
            arg => arg
                .strip_prefix("--profile=")
                .or_else(|| arg.strip_prefix("-p").filter(|name| !name.is_empty()))
                .map(|name| name.strip_prefix('=').unwrap_or(name))
                .or(selected),
        };
    }
    selected
}

/// The servers the account's config and the selected profile file define
/// under `mcp_servers`.
fn configured_servers(
    extra_args: &[String],
    login_env: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>> {
    let config = AccountConfig::read(extra_args, login_env);
    let mut names = BTreeSet::new();
    for table in [config.base?, config.profile?] {
        if let Some(servers) = table.get("mcp_servers").and_then(toml::Value::as_table) {
            names.extend(servers.keys().cloned());
        }
    }
    Ok(names)
}

/// `{ <name> = { enabled = false }, ... }` for each configured server that
/// `mcps` does not name.
fn unlisted_servers(
    mcps: &[crate::config::McpName],
    configured: &BTreeSet<String>,
) -> toml_edit::InlineTable {
    let mut disabled = toml_edit::InlineTable::new();
    for name in configured {
        if name == crate::mcp::catalog::SERVER_NAME
            || mcps.iter().any(|listed| listed.user_server() == Some(name))
        {
            continue;
        }
        let mut entry = toml_edit::InlineTable::new();
        entry.insert("enabled", false.into());
        disabled.insert(name, entry.into());
    }
    disabled
}

/// The override that switches RimZ's server off, when the one the arguments
/// pass last on its `enabled` is false, given as `-c <kv>`, `--config <kv>`,
/// or `--config=<kv>`. Codex applies overrides in argv order, and a table
/// value replaces what earlier overrides set under its key.
fn rimz_switched_off(args: &[String]) -> Option<(&str, &str)> {
    let server = format!("mcp_servers.{}", crate::mcp::catalog::SERVER_NAME);
    let mut switch = None;
    for (index, arg) in args.iter().enumerate() {
        let argument = match (arg.as_str(), args.get(index + 1)) {
            ("-c" | "--config", Some(value)) => (arg.as_str(), value.as_str()),
            _ => match arg.strip_prefix("--config=") {
                Some(value) => ("--config", value),
                None => continue,
            },
        };
        let Some((key, value)) = argument.1.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let Ok(table) = toml::from_str::<toml::Table>(&format!("value = {value}")) else {
            continue;
        };
        let value = &table["value"];
        let enabled = if key == "mcp_servers" {
            value
                .get(crate::mcp::catalog::SERVER_NAME)
                .and_then(|entry| entry.get("enabled"))
        } else if key == server {
            value.get("enabled")
        } else if key == format!("{server}.enabled") {
            Some(value)
        } else {
            continue;
        };
        switch = (enabled.and_then(toml::Value::as_bool) == Some(false)).then_some(argument);
    }
    switch
}

/// Codex's `omit_tools_from` for a load mode: always keeps a server's tools
/// out of deferral, deferred restores Codex's default.
fn omit_tools_from(mode: crate::mcp::catalog::LoadMode) -> toml_edit::Array {
    match mode {
        crate::mcp::catalog::LoadMode::Always => ["deferred"].into_iter().collect(),
        crate::mcp::catalog::LoadMode::Deferred => toml_edit::Array::new(),
    }
}

impl crate::agents::capabilities::LaunchCapability for CodexAdapter {
    fn inherit_model(
        &self,
        parent: &crate::agents::AgentState,
    ) -> std::result::Result<Option<String>, String> {
        Ok(parent.current_model().map(str::to_owned))
    }

    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Native
    }

    fn shared_home_entries(&self) -> &'static [crate::agents::capabilities::SharedHomeEntry] {
        use crate::agents::capabilities::{
            SharedHomeEntry,
            SharedHomeKind::{Dir, File},
        };
        &[
            SharedHomeEntry {
                name: "config.toml",
                kind: File,
            },
            SharedHomeEntry {
                name: "AGENTS.md",
                kind: File,
            },
            SharedHomeEntry {
                name: "rules",
                kind: Dir,
            },
        ]
    }

    fn private_home_entries(&self) -> &'static [&'static str] {
        &[
            "auth.json",
            "app-server-control",
            "app-server-daemon",
            "packages",
            "models_cache.json",
            "mention_usage.json",
        ]
    }

    fn history_home_entries(&self) -> &'static [&'static str] {
        &["sessions", "archived_sessions"]
    }

    fn shared_database_home_env_key(&self) -> Option<&'static str> {
        Some(SQLITE_HOME_ENV)
    }

    fn min_version(&self) -> Option<super::version::CliVersion> {
        Some(MIN_MANAGED_LAUNCH)
    }

    fn rejected_extra_arg(
        &self,
        extra_args: &[String],
    ) -> Option<crate::agents::capabilities::RejectedLaunchArg> {
        (!crate::agents::PresetArgMatcher::Flag(vec!["--remote".to_owned()])
            .occurrences(extra_args)
            .is_empty())
        .then_some(crate::agents::capabilities::RejectedLaunchArg {
            flag: "--remote",
            reason: "managed panes run embedded (--no-daemon); remove --remote from the launch args",
        })
    }

    fn resolve_model_alias(
        &self,
        request: crate::agents::capabilities::ModelAliasRequest<'_>,
        source: Option<&mut dyn crate::agents::capabilities::ModelCatalogSource>,
    ) -> Option<crate::agents::capabilities::ModelAliasResolution> {
        model_alias::resolve(request, source)
    }

    fn cached_model_catalog(
        &self,
        paths: &crate::RuntimePaths,
        login: &crate::ids::LoginKey,
    ) -> Option<crate::agents::capabilities::CachedModelCatalog> {
        model_alias::cached_catalog(paths, login)
    }
    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["CODEX_HOME"]
    }

    /// Codex's shared config, credentials, and control-socket home: a
    /// non-empty `CODEX_HOME`, else `$HOME/.codex`.
    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        if let Some(raw) = env.get("CODEX_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(raw));
        }
        env.get("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| PathBuf::from(home).join(".codex"))
    }

    fn manual_skill(&self) -> ManualSkill {
        ManualSkill::OpenAiPolicy
    }

    fn model_config_path(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        install::codex_config_path(env).ok()
    }

    fn is_interactive_process(&self, command: &str) -> bool {
        process::is_interactive_process(command)
    }

    fn default_launch_model(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        configured_model(login_env)
    }

    fn configured_identity(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> (Option<String>, Option<String>) {
        (
            configured_model(login_env),
            configured_reasoning_effort(login_env),
        )
    }

    fn append_system_text_channel(&self) -> Option<SystemTextChannel> {
        Some(SystemTextChannel::ConfigKey {
            flags: vec!["-c".to_owned(), "--config".to_owned()],
            key: "developer_instructions".to_owned(),
        })
    }

    fn configure_launch_args(
        &self,
        request: &crate::agents::capabilities::LaunchArgsRequest<'_>,
        extra_args: &mut Vec<String>,
    ) {
        let disable_feature = |extra_args: &mut Vec<String>, keys: &[&str], feature: &str| {
            for key in keys {
                crate::agents::PresetArgMatcher::ConfigKey {
                    flags: vec!["-c".to_owned(), "--config".to_owned()],
                    key: (*key).to_owned(),
                }
                .remove_occurrences(extra_args);
            }
            let enables = crate::agents::PresetArgMatcher::Flag(vec!["--enable".to_owned()]);
            for occurrence in enables.occurrences(extra_args).iter().rev() {
                if occurrence.value == feature {
                    extra_args.drain(occurrence.argv_range.clone());
                }
            }
            for key in keys {
                extra_args.extend(["-c".to_owned(), format!("{key}=false")]);
            }
        };
        if request.disable_native_subagents {
            disable_feature(
                extra_args,
                &["agents.enabled", "features.multi_agent_v2"],
                "multi_agent_v2",
            );
        }
        if request.disable_native_ask {
            disable_feature(
                extra_args,
                &[
                    "features.default_mode_request_user_input",
                    "tools.experimental_request_user_input.enabled",
                ],
                "default_mode_request_user_input",
            );
        }
        if let Some(roots) = request.permission_roots {
            let roots = roots
                .iter()
                .map(PathBuf::as_path)
                .chain(request.added_dirs.iter().map(Path::new));
            configure_room_permissions(
                extra_args,
                request.login_env,
                request.cwd,
                request.main_root,
                roots,
                request.isolation,
            );
        }
    }

    fn takes_mcp_servers(&self) -> bool {
        true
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
        let mut warnings = Vec::new();
        let mut unapplied = Vec::new();
        let listed = launch.mcps.unwrap_or_default();
        let limits = crate::config::mcps_limit(launch.mcps);
        let user_marks: Vec<_> = listed
            .iter()
            .filter(|entry| entry.user_server().is_some() && entry.mode().is_some())
            .collect();
        let configured = (limits || !user_marks.is_empty())
            .then(|| configured_servers(extra_args, launch.login_env));
        if limits && let Some(configured) = &configured {
            match configured {
                Ok(configured) => {
                    let disabled = unlisted_servers(listed, configured);
                    // Before any dotted `mcp_servers.*` override: the table
                    // form given after one drops the server that override
                    // named.
                    if !disabled.is_empty() {
                        extra_args
                            .splice(0..0, ["-c".to_owned(), format!("mcp_servers={disabled}")]);
                    }
                }
                Err(error) => warnings.push(format!(
                    "the profile's mcps list switches off none of the account's Codex MCP \
                     servers: {error}"
                )),
            }
        }
        let mut marks = Vec::new();
        for entry in listed.iter().filter(|entry| entry.mode().is_some()) {
            let mut not_applied = |reason: String| unapplied.push(launch.unapplied(entry, reason));
            let name = entry.name();
            if let Some(capability) = entry.capability() {
                not_applied(format!(
                    "Codex takes a load mode per server, so {} loads as the {} server does",
                    capability.name(),
                    crate::mcp::catalog::SERVER_NAME
                ));
            } else if entry.user_server().is_none() {
                if launch.server.is_none() {
                    not_applied("RimZ's MCP server is off for this launch".into());
                }
            } else if name.contains(['.', '=']) {
                not_applied(
                    "a Codex -c override cannot name a server whose name holds a `.` or `=`".into(),
                );
            } else {
                match &configured {
                    Some(Ok(configured)) if configured.contains(name) => marks.push(entry),
                    Some(Err(error)) => not_applied(error.to_string()),
                    _ => not_applied(format!(
                        "the account's Codex config defines no MCP server `{name}`"
                    )),
                }
            }
        }
        for entry in marks {
            let Some(mode) = entry.mode() else { continue };
            extra_args.extend([
                "-c".to_owned(),
                format!(
                    "mcp_servers.{}.omit_tools_from={}",
                    entry.name(),
                    omit_tools_from(mode)
                ),
            ]);
        }
        if let Some(server) = &launch.server {
            let mode = if server.grant { "approve" } else { "prompt" };
            // Codex clears a server's environment down to `env_vars`, named
            // before the login shell's startup files ran: the server takes the
            // rest from its Codex parent.
            let args: toml_edit::Array = server
                .args
                .iter()
                .map(String::as_str)
                .chain(["--parent-env"])
                .collect();
            let mut entries: Vec<(&str, toml_edit::Value)> = vec![
                ("command", server.command.to_string_lossy().as_ref().into()),
                ("args", args.into()),
                (
                    "env_vars",
                    server.env_names.iter().collect::<toml_edit::Array>().into(),
                ),
                (
                    "tool_timeout_sec",
                    i64::from(crate::mcp::catalog::SERVER_CALL_TIMEOUT_SECS).into(),
                ),
                ("default_tools_approval_mode", mode.into()),
            ];
            let server_mode = listed
                .iter()
                .find(|entry| entry.name() == crate::mcp::catalog::SERVER_NAME)
                .and_then(crate::config::McpName::mode);
            if let Some(mode) = server_mode {
                entries.push(("omit_tools_from", omit_tools_from(mode).into()));
            }
            for (field, value) in entries {
                extra_args.extend([
                    "-c".to_owned(),
                    format!(
                        "mcp_servers.{}.{field}={value}",
                        crate::mcp::catalog::SERVER_NAME
                    ),
                ]);
            }
        }
        Ok((warnings, unapplied))
    }

    fn rimz_server_switched_off<'a>(&self, extra_args: &'a [String]) -> Option<(&'a str, &'a str)> {
        rimz_switched_off(extra_args)
    }

    fn has_native_sandbox(&self) -> bool {
        true
    }

    fn added_dirs(&self) -> AddedDirs {
        AddedDirs::FileAccess {
            unloaded: ".codex config, hooks, and AGENTS.md",
        }
    }
}

fn configure_room_permissions<'a>(
    extra_args: &mut Vec<String>,
    login_env: &BTreeMap<String, String>,
    cwd: &Path,
    main_root: Option<&Path>,
    roots: impl IntoIterator<Item = &'a Path>,
    isolation: crate::config::Isolation,
) {
    enum Selection {
        Legacy(Option<toml::Value>),
        Profile(toml::Value),
    }

    if extra_args
        .iter()
        .any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox" || arg == "--yolo")
    {
        return;
    }
    let flag_value = |flags: &[&str]| {
        crate::agents::PresetArgMatcher::Flag(flags.iter().map(|flag| (*flag).to_owned()).collect())
            .occurrences(extra_args)
            .last()
            .map(|entry| entry.value.clone())
    };
    let config_value = |key: &str| {
        crate::agents::PresetArgMatcher::ConfigKey {
            flags: vec!["-c".to_owned(), "--config".to_owned()],
            key: key.to_owned(),
        }
        .occurrences(extra_args)
        .last()
        .map(|entry| {
            entry
                .value
                .parse::<toml::Value>()
                .unwrap_or_else(|_| toml::Value::String(entry.value.clone()))
        })
    };
    let config = AccountConfig::read(extra_args, login_env);
    let config_path = config.path;
    let base = config.base.unwrap_or_default();
    let profile = config.profile.unwrap_or_default();
    let markers = config_value("project_root_markers").or_else(|| {
        profile
            .get("project_root_markers")
            .or_else(|| base.get("project_root_markers"))
            .cloned()
    });
    let projects = project_permission_layers(
        cwd,
        main_root,
        config_path.as_deref().and_then(Path::parent),
        &base,
        &profile,
        markers,
    );
    let layers = || projects.iter().rev().chain([&profile, &base]);
    let setting = |key: &str| layers().find_map(|config| config.get(key));
    let selection = if let Some(mode) = flag_value(&["--sandbox", "-s"]) {
        Selection::Legacy(Some(toml::Value::String(mode)))
    } else if let Some(profile) = config_value("default_permissions") {
        Selection::Profile(profile)
    } else if let Some(mode) = config_value("sandbox_mode") {
        Selection::Legacy(Some(mode))
    } else if extra_args
        .iter()
        .any(|arg| arg == "--approve-for-me" || arg == "--not-so-yolo")
    {
        Selection::Legacy(Some(toml::Value::String("workspace-write".to_owned())))
    } else if let Some(profile) = setting("default_permissions") {
        Selection::Profile(profile.clone())
    } else {
        Selection::Legacy(setting("sandbox_mode").cloned())
    };
    let user_roots = config_value("sandbox_workspace_write.writable_roots").or_else(|| {
        layers()
            .find_map(|config| config.get("sandbox_workspace_write")?.get("writable_roots"))
            .cloned()
    });
    if isolation == crate::config::Isolation::Sandbox
        && matches!(&selection, Selection::Legacy(None))
    {
        extra_args.extend(["--sandbox".into(), "workspace-write".into()]);
    }
    match selection {
        Selection::Legacy(mode) => {
            if mode
                .as_ref()
                .is_some_and(|mode| mode.as_str() != Some("workspace-write"))
            {
                return;
            }
            let mut writable_roots = toml_edit::Array::new();
            if let Some(user_roots) = user_roots {
                let Some(user_roots) = user_roots.as_array() else {
                    return;
                };
                for root in user_roots {
                    let Some(root) = root.as_str() else {
                        return;
                    };
                    writable_roots.push(root);
                }
            }
            for root in roots {
                writable_roots.push(root.to_string_lossy().into_owned());
            }
            extra_args.extend([
                "-c".to_owned(),
                format!("sandbox_workspace_write.writable_roots={writable_roots}"),
            ]);
        }
        Selection::Profile(profile) => {
            let Some(profile) = profile.as_str() else {
                return;
            };
            if profile == ":workspace" {
                for root in roots {
                    extra_args
                        .extend(["--add-dir".to_owned(), root.to_string_lossy().into_owned()]);
                }
                return;
            }
            // Codex splits a `-c` key on `.` without unquoting, so only a
            // bare TOML key addresses the user's profile; built-ins (`:`) are not bare.
            let bare_key = !profile.is_empty()
                && profile
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
            if !bare_key {
                return;
            }
            let mut workspace_roots = toml_edit::InlineTable::new();
            for root in roots {
                workspace_roots.insert(root.to_string_lossy().into_owned(), true.into());
            }
            extra_args.extend([
                "-c".to_owned(),
                format!("permissions.{profile}.workspace_roots={workspace_roots}"),
            ]);
        }
    }
}

impl crate::agents::capabilities::SessionCapability for CodexAdapter {
    fn locate_session(
        &self,
        session_id: &crate::ids::AgentSessionId,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::session::LocalSessionLookup {
        local_sessions::locate(session_id, login_env)
            .map(Box::new)
            .map_or(
                crate::agents::session::LocalSessionLookup::NotFound,
                crate::agents::session::LocalSessionLookup::Found,
            )
    }

    fn daemon_session_evidence(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> super::session::DaemonSessionEvidence {
        let pids = codex_daemon_pids();
        let loaded_session_ids = (!pids.is_empty())
            .then(|| loaded_daemon_threads(login_env))
            .flatten();
        super::session::DaemonSessionEvidence {
            pids,
            loaded_session_ids,
        }
    }

    fn turn_death_needs_pane_confirmation(&self, error: &AgentTurnError) -> bool {
        turn_death_needs_pane_confirmation(error)
    }

    fn refine_turn_death_from_frame(&self, error: &mut AgentTurnError, frame: &str) {
        refine_turn_death_from_frame(error, frame);
    }

    fn infer_turn_death_from_spent_window(
        &self,
        error: &mut AgentTurnError,
        capacity: Option<&super::ProviderCapacity>,
        now: Timestamp,
    ) {
        infer_turn_death_from_spent_window(error, capacity, now);
    }

    fn discover_local_sessions(
        &self,
        workspaces: &[&Path],
        login_env: &BTreeMap<String, String>,
    ) -> Vec<super::LocalSessionObservation> {
        local_sessions::discover(workspaces, login_env)
    }

    fn discover_pane_sessions(
        &self,
        demand: &[crate::agents::session::PaneSessionDemand],
        login_env: &BTreeMap<String, String>,
        now: Timestamp,
    ) -> Option<Vec<super::LocalSessionObservation>> {
        Some(local_sessions::discover_panes(demand, login_env, now))
    }

    /// `codex resume <id>` resolves the UUID to its rollout file and restores
    fn resumed_session_id_from_cmdline(&self, cmdline: &str) -> Option<crate::ids::AgentSessionId> {
        codex_resumed_session_id_from_cmdline(cmdline)
    }
}

impl crate::agents::capabilities::TranscriptCapability for CodexAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        parse_messages(lines)
    }
}

impl crate::agents::capabilities::ContextCapability for CodexAdapter {
    fn native_compaction(
        &self,
        configured: Option<u64>,
        window: u64,
        _capacity: Option<u64>,
        limits: Option<&crate::agents::context::ModelContextLimits>,
    ) -> Option<crate::agents::registry::NativeCompaction> {
        let percent = limits
            .and_then(|limits| limits.usable_percent)
            .filter(|percent| (1..=100).contains(percent))
            .unwrap_or(95);
        let raw = u128::from(window) * 100 / u128::from(percent);
        let cap = raw * 9 / 10;
        let target = configured
            .or_else(|| limits.and_then(|limits| limits.own_compact_limit))
            .map(u128::from)
            .unwrap_or(cap);
        let point = target.min(cap).min(u128::from(window)) as u64;
        let raw_window = u64::try_from(raw).unwrap_or(u64::MAX);
        Some(crate::agents::registry::NativeCompaction {
            point,
            capacity: limits
                .and_then(|limits| limits.max_window)
                .unwrap_or(raw_window),
            raw_window,
            lowered: configured.filter(|configured| point < *configured),
        })
    }

    fn prompt_cache_ttl(
        &self,
        sign_in: Option<crate::agents::context::SignIn>,
    ) -> Option<crate::agents::context::PromptCacheLifetime> {
        let seconds = match sign_in {
            Some(crate::agents::context::SignIn::Subscription) => 12 * 3600,
            _ => 30 * 60,
        };
        Some(crate::agents::context::PromptCacheLifetime::For(
            std::time::Duration::from_secs(seconds),
        ))
    }

    /// Codex has no statusline, so app-server-owned metadata (rate-limit
    /// windows, model display name, thread preview/name, version) refreshes
    /// out-of-band on turn boundaries: `SessionStart` populates it early (rate
    /// limits + model need no thread); `UserPromptSubmit`/`Stop` keep it
    /// current. Per-tool events are excluded — an app-server spawn per tool call
    /// is too frequent. Local transcript usage has its own stat-gated inline
    /// refresh below, where the local session index also supplies the automatic
    /// thread name.
    /// Explicit card refresh also requests this helper; periodic passes read only local context.
    fn context_refresh_spawn(
        &self,
        trigger: RefreshTrigger<'_>,
        ctx: &LifecycleRefreshCtx<'_>,
    ) -> Option<RefreshSpawn> {
        if let RefreshTrigger::Hook(event_name) = trigger
            && !matches!(event_name, "SessionStart" | "UserPromptSubmit" | "Stop")
        {
            return None;
        }
        let args = crate::agents::refresh_context_argv(self.spec().kind, ctx);
        Some(RefreshSpawn { args })
    }

    /// Two sources in one pass: local context (rollout, title, model limits), and the
    /// app-server's read-only enrichment (rate-limit windows, model display
    /// name, thread name/preview, version) only when its own fields are stale.
    /// The expensive app-server read is throttled by [`app_server_due`].
    fn refresh_session_context(
        &self,
        input: &SessionContextInput<'_>,
    ) -> Option<SessionContextRefresh> {
        let model_hint = input.model.or_else(|| {
            input
                .prior
                .and_then(|record| record.context.model_id.as_deref())
        });
        let local = self.local_context_refresh(
            RefreshTrigger::Tick,
            &LocalContextRefreshCtx {
                open_permission_since: None,
                prior_permission_settle: input
                    .prior
                    .and_then(|record| record.context.permission_settle),
                login_env: input.login_env,
                agent_id: input.session_id,
                model_hint,
                prior_session_name: input
                    .prior
                    .and_then(|record| record.context.session_name.as_deref()),
                prior_model_display_name: input
                    .prior
                    .and_then(|record| record.context.model_display_name.as_deref()),
                current_transcript_path: None,
                prior_transcript_path: input
                    .prior
                    .and_then(|record| record.transcript_path.as_deref()),
                prior_transcript_stat: input
                    .prior
                    .and_then(|record| record.transcript_stat.as_ref()),
                prior_spend_fold: input.prior.and_then(|record| record.spend_fold.as_ref()),
                prior_model_context_limits_key: input
                    .prior
                    .and_then(|record| record.model_context_limits_key.as_ref()),
                shared_pricing_cache_path: input.pricing_cache_path,
            },
        );
        if !app_server_due(input.prior) {
            return local.map(|local| SessionContextRefresh {
                local: Some(local),
                ..SessionContextRefresh::default()
            });
        }
        let mut observation = refresh_app_server_enrichment(
            Some(input.session_id),
            input.model,
            input.broker_socket,
            input.login_env,
        );
        if let Some((_, observation)) = observation.as_mut() {
            observation.preserve_prior_rate_limits(input.prior);
        }
        let realtime_usage = observation.as_ref().and_then(|(identity, observation)| {
            observation
                .account_usage()
                .map(|usage| (identity.clone(), usage))
        });
        Some(SessionContextRefresh {
            local,
            observed: observation.map(|(_, observation)| observation.context),
            realtime_usage,
        })
    }

    fn merge_session_context(
        &self,
        record: &mut crate::agents::context::record::AgentContextRecord,
        observed: &AgentContext,
    ) -> bool {
        merge_app_server_context(record, observed)
    }

    fn local_context_refresh(
        &self,
        trigger: RefreshTrigger<'_>,
        ctx: &LocalContextRefreshCtx<'_>,
    ) -> Option<LocalContextRefresh> {
        if let RefreshTrigger::Hook(event_name) = trigger
            && !matches!(
                event_name,
                "SessionStart" | "UserPromptSubmit" | "PostToolUse" | "Stop"
            )
        {
            return None;
        }
        refresh_local_context_under(ctx, self.config_home(ctx.login_env).as_deref())
    }
}

fn refresh_local_context_under(
    ctx: &LocalContextRefreshCtx<'_>,
    codex_home: Option<&Path>,
) -> Option<LocalContextRefresh> {
    let mut refresh = refresh_transcript_context(ctx);
    let session_name = codex_home
        .and_then(|home| session_index::session_name_under(home, ctx.agent_id))
        .filter(|name| Some(name.as_str()) != ctx.prior_session_name);
    let model = refresh
        .as_ref()
        .and_then(|refresh| match &refresh.context.model_id {
            FieldPatch::Set(model) => Some(model.as_str()),
            _ => None,
        })
        .or(ctx.model_hint);
    let catalog_path = codex_home.map(|home| home.join("models_cache.json"));
    let config_path = transcript::configured_config_path(ctx.login_env);
    let limits_key = model.map(
        |model| crate::agents::context::record::ModelContextLimitsKey {
            model: model.to_owned(),
            catalog: catalog_path
                .as_deref()
                .and_then(super::TranscriptStat::from_path),
            config: config_path
                .as_deref()
                .and_then(super::TranscriptStat::from_path),
        },
    );
    let limits_changed = limits_key
        .as_ref()
        .is_some_and(|key| Some(key) != ctx.prior_model_context_limits_key);
    if refresh.is_none() && session_name.is_none() && !limits_changed {
        return None;
    }
    let enriched = refresh.get_or_insert_with(|| LocalContextRefresh {
        transcript_path: ctx.prior_transcript_path.map(str::to_owned),
        transcript_stat: ctx.prior_transcript_stat.copied(),
        ..LocalContextRefresh::default()
    });
    if let Some(session_name) = session_name {
        enriched.context.session_name = FieldPatch::Set(session_name);
    }
    if let Some(key) = limits_key.as_ref().filter(|_| limits_changed) {
        enriched.context.model_context_limits = FieldPatch::Set(transcript::model_context_limits(
            &key.model,
            catalog_path.as_deref(),
            config_path.as_deref(),
        ));
    }
    enriched.model_context_limits_key =
        limits_key.or_else(|| ctx.prior_model_context_limits_key.cloned());
    refresh
}

fn redeem_reset_credit(
    login_env: &BTreeMap<String, String>,
) -> std::result::Result<super::account::ResetCreditOffer, String> {
    let (credentials, base_url) =
        oauth_usage::load_configured_credentials(login_env).map_err(|error| error.to_string())?;
    let identity = credentials.account_usage_identity();
    let usage = oauth_usage::fetch_usage_with_url(
        &oauth_usage::usage_url(base_url.as_deref()),
        &credentials,
    )
    .map_err(|error| error.to_string())?;
    let (credits, details) = oauth_usage::fetch_reset_credit_state(
        &oauth_usage::reset_credits_url(base_url.as_deref()),
        &credentials,
    )
    .map_err(|error| error.to_string())?;
    let capacity = usage
        .rate_limits
        .as_ref()
        .map(|limits| super::ProviderCapacity::from_windows(limits.windows.clone()));
    let credit_id = oauth_usage::select_reset_credit_id(&details).map(ToOwned::to_owned);
    Ok(super::account::ResetCreditOffer::new(
        capacity,
        credits,
        usage.extra_credits,
        CodexResetCreditAction {
            credentials,
            base_url,
            credit_id,
            identity,
        },
    ))
}

impl crate::agents::capabilities::AccountCapability for CodexAdapter {
    fn reset_credit_redeemer(&self) -> Option<super::account::ResetCreditRedeemer> {
        Some(redeem_reset_credit)
    }

    fn probe_account(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::account::AccountProbe {
        account::probe(login_env)
    }

    fn probe_account_usage(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::AccountUsageProbe {
        oauth_usage::probe_usage(login_env)
    }

    fn probe_realtime_account_usage(
        &self,
        runtime: &crate::RuntimePaths,
        login_env: &BTreeMap<String, String>,
    ) -> Option<(super::AccountUsageIdentity, AccountUsageSnapshot)> {
        refresh_app_server_enrichment(
            None,
            None,
            Some(&runtime.codex_app_server_socket_path()),
            login_env,
        )
        .and_then(|(identity, observation)| {
            observation.account_usage().map(|usage| (identity, usage))
        })
    }
}

struct CodexResetCreditAction {
    credentials: oauth_usage::CodexOauthCredentials,
    base_url: Option<String>,
    credit_id: Option<String>,
    identity: super::AccountUsageIdentity,
}

impl super::account::ResetCreditAction for CodexResetCreditAction {
    fn consume(
        self: Box<Self>,
        request_id: &str,
    ) -> std::result::Result<super::account::ResetCreditResult, String> {
        let outcome = oauth_usage::consume_reset_credit(
            &self.credentials,
            self.base_url.as_deref(),
            request_id,
            self.credit_id.as_deref(),
        )
        .map_err(|error| error.to_string())?;
        let code = match outcome.code {
            oauth_usage::ConsumeCode::Reset => super::account::RedemptionCode::Reset,
            oauth_usage::ConsumeCode::NothingToReset => {
                super::account::RedemptionCode::NothingToReset
            }
            oauth_usage::ConsumeCode::NoCredit => super::account::RedemptionCode::NoCredit,
            oauth_usage::ConsumeCode::AlreadyRedeemed => {
                super::account::RedemptionCode::AlreadyRedeemed
            }
            oauth_usage::ConsumeCode::Unknown => super::account::RedemptionCode::Unknown,
        };
        let (refreshed, refresh_error) = if code == super::account::RedemptionCode::Reset {
            match oauth_usage::fetch_usage_with_url(
                &oauth_usage::usage_url(self.base_url.as_deref()),
                &self.credentials,
            ) {
                Ok(mut snapshot) => {
                    snapshot.reset_credits = oauth_usage::fetch_reset_credit_state(
                        &oauth_usage::reset_credits_url(self.base_url.as_deref()),
                        &self.credentials,
                    )
                    .ok()
                    .map(|(credits, _)| credits);
                    (Some((self.identity, snapshot)), None)
                }
                Err(error) => (None, Some(error.to_string())),
            }
        } else {
            (None, None)
        };
        Ok(super::account::ResetCreditResult {
            outcome: code,
            windows_reset: outcome.windows_reset,
            refreshed,
            refresh_error,
        })
    }
}

impl crate::agents::capabilities::SpendingCapability for CodexAdapter {
    fn spending_session_id<'p>(&self, path: &'p Path) -> Option<&'p str> {
        local_sessions::session_id_from_filename(path)
    }

    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        self.config_home(login_env)
            .into_iter()
            .filter_map(|home| {
                let active = crate::agents::spending::SpendingSourceTree::new(
                    home.join("sessions"),
                    "**/*.jsonl",
                )?
                .codex_dates();
                let archived = crate::agents::spending::SpendingSourceTree::new(
                    home.join("archived_sessions"),
                    "**/*.jsonl",
                )?
                .codex_dates();
                let legacy = crate::agents::spending::SpendingSourceTree::new(home, "**/*.jsonl")?
                    .filtered("codex-legacy-v3", spend::legacy_spend_relative)
                    .descend_filtered("codex-legacy-dirs-v3", spend::legacy_spend_relative);
                Some(crate::agents::spending::SpendingSource::group(vec![
                    active, archived, legacy,
                ]))
            })
            .collect()
    }

    fn session_transcript(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        if let Some(path) = prior_path.filter(|path| path.is_file()) {
            return Some(path.to_path_buf());
        }
        find_session_transcript(session_id, login_env)
    }

    /// Codex logs token counts, not dollars — each event is multiplied
    /// through the price book. The resume cursor carries the cumulative-total
    /// and tracked-model fold state, so a suffix parse subtracts exactly.
    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&crate::agents::spending::SpendCursor>,
        prices: &PriceBook,
    ) -> crate::agents::spending::SpendParse {
        spend::parse_codex_spend(path, resume, prices)
    }
}

impl crate::agents::capabilities::RuntimeControlCapability for CodexAdapter {
    fn runtime_control_readiness(
        &self,
        enabled: bool,
        login_env: &BTreeMap<String, String>,
        _project_root: Option<&Path>,
    ) -> super::runtime_control::RuntimeControlReadiness {
        app_server::daemon::readiness(enabled, login_env)
    }

    fn ensure_runtime_control(&self, enabled: bool, login_env: &BTreeMap<String, String>) {
        app_server::daemon::ensure(enabled, login_env);
    }

    fn reconcile_runtime_control(
        &self,
        enabled: bool,
        login_env: &BTreeMap<String, String>,
    ) -> std::result::Result<(), super::runtime_control::RuntimeControlError> {
        app_server::daemon::reconcile(enabled, login_env)
            .map_err(|error| super::runtime_control::RuntimeControlError::new("codex", error))
    }

    fn runtime_control_advisory(&self, login_env: &BTreeMap<String, String>) -> Option<String> {
        app_server::daemon::updater_skew(login_env).map(|skew| skew.to_string())
    }

    fn runtime_control_writes_history(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> super::runtime_control::DaemonSessions {
        app_server::daemon::writes_history(login_env)
    }
}

/// One Codex hook payload, parsed once by event name: exactly one typed
/// payload, or none for `Interrupt` and names this adapter does not type.
enum CodexHook {
    SessionStart(CodexSessionStart),
    UserPromptSubmit(CodexUserPromptSubmit),
    SubagentStart(CodexSubagentStart),
    SubagentStop(CodexSubagentStop),
    PreToolUse(CodexPreToolUse),
    PermissionRequest(CodexPermissionRequest),
    PostToolUse(CodexPostToolUse),
    PreCompact(CodexPreCompact),
    PostCompact(CodexPostCompact),
    Stop(CodexStop),
    Interrupt,
    Other,
}

struct CodexChild<'a> {
    identity: &'a CodexChildIdentity,
    common: &'a CodexCommon,
}

impl CodexChild<'_> {
    fn is_distinct(&self) -> bool {
        let child = self
            .identity
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let parent = self
            .common
            .common
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        matches!((child, parent), (Some(child), Some(parent)) if child != parent)
    }
}

impl CodexHook {
    fn parse(event_name: &str, payload: &Value) -> Self {
        match event_name {
            "SessionStart" => Self::SessionStart(decode_or_default(payload)),
            "UserPromptSubmit" => Self::UserPromptSubmit(decode_or_default(payload)),
            "SubagentStart" => Self::SubagentStart(decode_or_default(payload)),
            "SubagentStop" => Self::SubagentStop(decode_or_default(payload)),
            "PreToolUse" => Self::PreToolUse(decode_or_default(payload)),
            "PermissionRequest" => Self::PermissionRequest(decode_or_default(payload)),
            "PostToolUse" => Self::PostToolUse(CodexPostToolUse::decode(payload)),
            "PreCompact" => Self::PreCompact(decode_or_default(payload)),
            "PostCompact" => Self::PostCompact(decode_or_default(payload)),
            "Stop" => Self::Stop(decode_or_default(payload)),
            "Interrupt" => Self::Interrupt,
            _ => Self::Other,
        }
    }

    fn is_side_conversation_start(&self) -> bool {
        matches!(
            self,
            Self::SessionStart(start)
                if start.source == SessionSource::Fork
                    && start.common.transcript_path.as_deref().is_none_or(str::is_empty)
        )
    }

    fn child(&self) -> Option<CodexChild<'_>> {
        let (identity, common) = match self {
            Self::SubagentStart(p) => (&p.child, &p.common),
            Self::SubagentStop(p) => (&p.child, &p.common),
            Self::UserPromptSubmit(p) => (&p.child, &p.common),
            Self::PreToolUse(p) => (&p.child, &p.common),
            Self::PermissionRequest(p) => (&p.child, &p.common),
            Self::PostToolUse(p) => (&p.child, &p.common),
            Self::PreCompact(p) => (&p.child, &p.common),
            Self::PostCompact(p) => (&p.child, &p.common),
            Self::SessionStart(_) | Self::Stop(_) | Self::Interrupt | Self::Other => return None,
        };
        Some(CodexChild { identity, common })
    }

    fn distinct_child_id(&self) -> Option<&str> {
        let child = self.child()?;
        child
            .is_distinct()
            .then_some(child.identity.agent_id.as_deref())
            .flatten()
    }

    fn hook_model(&self) -> Option<String> {
        match self {
            Self::SessionStart(session) => session.common.model.clone(),
            _ => self.child()?.common.model.clone(),
        }
    }
}

fn map_codex_lifecycle_signal(
    spec: &AgentSpec,
    payload: &Value,
    hook: &CodexHook,
    turn_error: Option<&AgentTurnError>,
    plan_proposed: bool,
) -> Option<LifecycleSignal> {
    let errored = || stop_payload_errored(payload) || turn_error.is_some();
    let awaiting = |kind, permission_tool| LifecycleSignal::AwaitingInput {
        extra_questions: 0,
        kind,
        ask_id: None,
        detail: None,
        native_key: None,
        granted_mode: None,
        permission_tool,
        plan_excerpt: None,
    };
    Some(match hook {
        CodexHook::SessionStart(start) => start.source.session_start_compaction_echo(),
        CodexHook::SubagentStart(_) => LifecycleSignal::SubagentStarted,
        CodexHook::UserPromptSubmit(_) => LifecycleSignal::TurnStarted { turn_id: None },
        CodexHook::SubagentStop(_) => LifecycleSignal::SubagentStopped { errored: errored() },
        CodexHook::Stop(_) if plan_proposed => awaiting(AskKind::PlanApproval, None),
        CodexHook::Stop(_) => LifecycleSignal::TurnEnded {
            errored: errored(),
            parked_on_background: false,
            turn_id: optional_payload_string(payload, &["turn_id"]),
        },
        CodexHook::PermissionRequest(request) => awaiting(
            AskKind::Permission,
            crate::agent_activity::ToolUse::from_parts(
                request.tool_name.as_deref(),
                request.tool_input.as_ref(),
                payload.get("cwd").and_then(Value::as_str),
            ),
        ),
        CodexHook::PostToolUse(tool) => LifecycleSignal::ToolUsed {
            effect: spec.tool_effect(payload),
            name: tool.tool_name.clone(),
            native_key: None,
            turn_id: tool.common.turn_id.clone(),
        },
        CodexHook::PreToolUse(tool) => match spec.blocking_tool_kind(tool.tool_name.as_deref()) {
            Some(kind) => awaiting(kind, None),
            None => LifecycleSignal::ToolUsed {
                effect: ToolEffect::Observed,
                name: None,
                native_key: None,
                turn_id: tool.common.turn_id.clone(),
            },
        },
        CodexHook::PreCompact(_) => LifecycleSignal::Compacting,
        CodexHook::PostCompact(compact) => LifecycleSignal::CompactionEnded {
            auto: compact.trigger.auto_flag(),
            failed: false,
            echo: false,
        },
        CodexHook::Interrupt => LifecycleSignal::TurnInterrupted {
            turn_id: optional_payload_string(payload, &["turn_id"]),
        },
        CodexHook::Other => return None,
    })
}

fn codex_transcript_path(payload: &Value, login_env: &BTreeMap<String, String>) -> Option<PathBuf> {
    optional_payload_string(payload, &["transcript_path"])
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| {
            optional_payload_string(payload, &["session_id"])
                .and_then(|id| find_session_transcript(&id, login_env))
        })
}

struct CodexChildTranscript {
    path: PathBuf,
    validated_header: Option<CodexRolloutHeader>,
}

fn codex_child_transcript_path(
    payload: &Value,
    child_id: &str,
    login_env: &BTreeMap<String, String>,
) -> Option<CodexChildTranscript> {
    optional_payload_string(payload, &["agent_transcript_path"])
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .map(|path| CodexChildTranscript {
            path,
            validated_header: None,
        })
        .or_else(|| {
            let path = optional_payload_string(payload, &["transcript_path"])
                .map(PathBuf::from)
                .filter(|path| path.is_file())?;
            let header = read_rollout_header(&path)?;
            (header.session_id.as_deref() == Some(child_id)).then_some(CodexChildTranscript {
                path,
                validated_header: Some(header),
            })
        })
        .or_else(|| {
            find_session_transcript(child_id, login_env).map(|path| CodexChildTranscript {
                path,
                validated_header: None,
            })
        })
}

struct CodexTranscriptObservation {
    path: Option<PathBuf>,
    header: Option<CodexRolloutHeader>,
    usage: TranscriptUsage,
    turn_error: Option<AgentTurnError>,
    plan_proposed: Option<self::transcript::PlanProposal>,
    child_outcome: Option<crate::agents::SubagentOutcome>,
}

fn codex_transcript_observation(
    payload: &Value,
    child_id: Option<&str>,
    need: TranscriptScanNeed<'_>,
    login_env: &BTreeMap<String, String>,
) -> CodexTranscriptObservation {
    let (path, validated_header) = match child_id {
        Some(child_id) => codex_child_transcript_path(payload, child_id, login_env)
            .map(|transcript| (Some(transcript.path), transcript.validated_header))
            .unwrap_or_default(),
        None => (codex_transcript_path(payload, login_env), None),
    };
    let header = child_id.and_then(|child_id| {
        let header = validated_header.or_else(|| path.as_deref().and_then(read_rollout_header))?;
        (header.session_id.as_deref() == Some(child_id)).then_some(header)
    });
    let tail = path.as_deref().and_then(read_transcript_tail);
    let (usage, outcome, turn_error) = tail
        .as_deref()
        .map(|tail| scan_transcript_tail(tail, need).into_parts())
        .unwrap_or_default();
    let child_outcome = match &outcome {
        Some(RestingTurnOutcome::Interrupted(_)) => Some(crate::agents::SubagentOutcome::Cancelled),
        Some(RestingTurnOutcome::Complete(_) | RestingTurnOutcome::PlanProposed(_)) => {
            Some(crate::agents::SubagentOutcome::Succeeded)
        }
        Some(RestingTurnOutcome::Died(_)) | None => None,
    };
    let plan_proposed = match outcome {
        Some(RestingTurnOutcome::PlanProposed(plan)) => Some(plan),
        Some(
            RestingTurnOutcome::Complete(_)
            | RestingTurnOutcome::Interrupted(_)
            | RestingTurnOutcome::Died(_),
        )
        | None => None,
    };
    CodexTranscriptObservation {
        path,
        header,
        usage,
        turn_error,
        plan_proposed,
        child_outcome,
    }
}

type ObservationIdentity = (
    Option<crate::ids::AgentSessionId>,
    Option<crate::ids::AgentSessionId>,
);

fn resolve_codex_observation_identity(
    kind: &str,
    event_name: &str,
    payload: &Value,
    hook: &CodexHook,
) -> Option<ObservationIdentity> {
    let child = hook.child();
    let subagent_event = matches!(
        hook,
        CodexHook::SubagentStart(_) | CodexHook::SubagentStop(_)
    ) || child.as_ref().is_some_and(CodexChild::is_distinct);
    if subagent_event {
        let child_id = child
            .as_ref()
            .and_then(|child| child.identity.agent_id.as_deref());
        let parent_id = child
            .as_ref()
            .and_then(|child| child.common.common.session_id.as_deref());
        match resolve_subagent_identity(kind, event_name, child_id, parent_id, payload) {
            SubagentIdentity::Resolved {
                agent_id,
                parent_agent_id,
            } => Some((Some(agent_id), Some(parent_agent_id))),
            SubagentIdentity::Quarantined => None,
        }
    } else {
        let typed_agent_id = child
            .as_ref()
            .and_then(|child| child.identity.agent_id.as_deref());
        let typed_session_id = child
            .as_ref()
            .and_then(|child| child.common.common.session_id.as_deref());
        let payload_agent_id = optional_payload_string(payload, &["agent_id"]);
        let payload_session_id = optional_payload_string(payload, &["session_id"]);
        match resolve_root_identity(
            kind,
            event_name,
            typed_agent_id.or(payload_agent_id.as_deref()),
            typed_session_id.or(payload_session_id.as_deref()),
        ) {
            RootIdentity::Root { agent_id } => Some((agent_id, None)),
            RootIdentity::ForeignChild => None,
        }
    }
}

fn build_codex_observation(
    payload: &Value,
    hook: &CodexHook,
    signal: LifecycleSignal,
    agent_id: Option<crate::ids::AgentSessionId>,
    parent_agent_id: Option<crate::ids::AgentSessionId>,
    transcript: CodexTranscriptObservation,
    login_env: &BTreeMap<String, String>,
) -> AgentLifecycleObservation {
    let header = transcript
        .header
        .as_ref()
        .filter(|header| header.is_non_root);
    let usage = transcript.usage;
    let usage_effort = usage.effort.clone();
    let is_subagent = parent_agent_id.is_some();
    let mut observation =
        AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
    observation.parent_agent_id = parent_agent_id;
    if matches!(hook, CodexHook::SubagentStop(_)) {
        observation.subagent_outcome = if matches!(
            observation.signal,
            LifecycleSignal::SubagentStopped { errored: true }
        ) {
            Some(crate::agents::SubagentOutcome::Failed)
        } else {
            transcript.child_outcome
        };
    }
    if is_subagent {
        let agent_type = hook
            .child()
            .and_then(|child| child.identity.agent_type.clone());
        observation.agent_name = header
            .and_then(|header| header.agent_nickname.clone())
            .or_else(|| agent_type.clone());
        observation.task = header
            .and_then(|header| header.agent_path.clone())
            .or_else(|| agent_type.clone());
        observation.launch.role = header
            .and_then(|header| header.agent_role.clone())
            .or(agent_type);
    } else {
        observation.task =
            sanitize_user_prompt(optional_payload_string(payload, &["task", "prompt"]).as_deref());
    }
    let user_prompt = match hook {
        CodexHook::UserPromptSubmit(prompt) => Some(prompt),
        _ => None,
    };
    observation.prompt = SanitizedPrompt::new(user_prompt.and_then(|p| p.prompt.as_deref()));
    observation.ask_queue = match hook {
        CodexHook::PostToolUse(tool) => ask::queued_questions(tool),
        CodexHook::UserPromptSubmit(p) => Some(
            p.prompt
                .as_deref()
                .and_then(ask::answered_questions)
                .unwrap_or_else(|| crate::agents::AskQueueEdit {
                    clear_all: true,
                    ..Default::default()
                }),
        ),
        _ => None,
    };
    if user_prompt.is_some()
        && observation
            .ask_queue
            .as_ref()
            .is_some_and(|edit| !edit.clear_all)
    {
        observation.prompt = None;
        observation.task = None;
    }
    observation.transcript_path = transcript
        .path
        .map(|path| path.to_string_lossy().into_owned());
    match usage.reading_update(Timestamp::UNIX_EPOCH) {
        CodexReading::Reading(reading) => observation.usage.write_reading(reading),
        CodexReading::Cleared(_) => observation.usage = AgentUsageSummary::cleared(),
        CodexReading::None => {}
    }
    observation.usage.context_window = usage.context_window;
    observation.launch.model = hook
        .hook_model()
        .or_else(|| optional_payload_string(payload, &["model"]))
        .or(usage.model)
        .or_else(|| is_subagent.then(|| configured_model(login_env)).flatten());
    observation.launch.effort = payload_reasoning_effort(payload)
        .or(usage_effort)
        .or_else(|| {
            is_subagent
                .then(|| configured_reasoning_effort(login_env))
                .flatten()
        });
    observation
}

/// Read Codex's read-only realtime details from the app-server and project them
/// onto an [`AgentContext`] for the session sidecar. Spawned out-of-band by
/// `rimz agents refresh-context` (never inline in a hook). The app-server owns
/// rate-limit windows, account plan, model display name, thread preview/name,
/// and version.
/// Transcript-derived tokens and cost are refreshed separately from the local
/// rollout tail, so an unreachable app-server never suppresses them.
///
/// The reading comes with the identity of the credentials read before it. When
/// `auth.json` moved during the read the reading is dropped whole, since the
/// identity no longer says whose it is.
fn refresh_app_server_enrichment(
    session_id: Option<&str>,
    model_hint: Option<&str>,
    broker_socket: Option<&Path>,
    login_env: &BTreeMap<String, String>,
) -> Option<(super::AccountUsageIdentity, AppServerObservation)> {
    oauth_usage::read_under_identity(login_env, || {
        CodexAppServer::observe_login(
            broker_socket,
            login_env,
            "codex",
            session_id,
            model_hint,
            Timestamp::now(),
        )
    })
}

/// The thread ids the per-user Codex app-server daemon currently holds in memory,
/// for the sidebar's daemon-mode ghost reap
/// ([`crate::store::snapshot::SidebarSnapshot::reap_runtime`]).
/// Connects to the daemon **specifically** — never a cold-spawn, whose empty set
/// would mass-reap — and reads `thread/loaded/list`. `None` when there is no daemon
/// to ask or its list cannot be trusted, which the caller reads as "unknown, keep
/// all". Spawned out-of-band by the sidebar producer; read-only, best-effort.
fn loaded_daemon_threads(
    login_env: &BTreeMap<String, String>,
) -> Option<std::collections::BTreeSet<String>> {
    let mut client = CodexAppServer::connect_daemon(login_env)?;
    let ids = client.loaded_threads().ok()?;
    Some(ids.into_iter().collect())
}

#[cfg(test)]
mod tests;
