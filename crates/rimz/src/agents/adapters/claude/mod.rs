//! Claude Code hook adapter.
//!
//! Classifies the blocking events (`PermissionRequest`, `PreToolUse:
//! ExitPlanMode`, `PreToolUse: AskUserQuestion`) and the lifecycle events
//! (`SessionStart` registers idle, `UserPromptSubmit` moves to running with
//! the prompt as task, `Stop` completes the turn — success, or failed on an
//! error signal, or back to running when `background_tasks` or `session_crons`
//! still has work pending, `SessionEnd` exits, `Notification` silent);
//! renders the Claude-shaped `hookSpecificOutput` / `updatedInput` decision
//! payload and the silent neutral fallback. Context budget is read from the
//! transcript tail.
//!
//! Owns hook install / uninstall through a non-destructive merge into
//! `~/.claude/settings.json` under per-matcher `_rimz_managed` markers. The
//! `PermissionRequest` blocking hook is marked `_rimz_sync = true`; an existing
//! async marker on it is a hard install error (see [`CLAUDE_HOOKS`] and
//! `docs/internals/agents/adapter_claude.md`). The `PreToolUse` blocking sub-events ride the
//! broad `PreToolUse` hook and self-classify from `tool_name`.

mod account;
mod ask;
mod folder_trust;
mod install;
mod json_edit;
mod local_context;
mod local_sessions;
mod managed_pricing;
mod mod_policy;
pub(in crate::agents) mod oauth_usage;
mod payloads;
mod remote_consent;
mod remote_control;
mod remote_liveness;
mod rimz_mod;
mod spend;
mod statusline;
mod subagent_cost;
mod subagents;

pub(crate) use crate::agents::capabilities::*;
use std::collections::BTreeMap;

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

#[cfg(test)]
use self::install::MANAGED_SOURCE;
use self::payloads::{ClaudeCommon, ClaudeHook};
use super::AskKind;
use super::RemoteControlStatus;
use super::context::reading::{
    CallSplit, ChannelReadingShape, ContextReading, ContextReadingShape, Occupancy,
    OccupancyMeasure,
};
use super::definition::{
    AgentSpec, Brand, Capabilities, CapabilityLevel, ConcernCoverage, CoverageAnnotations,
    DecoderObservations, HookContextReply, HookCoverage, HookInstallSupport, LifecycleAnnotations,
    LocalSessionDiscovery, NativeLifecycleSignals, PlanCapacities, PlanCapacity, PlanLabel,
    RealtimeCostReconciliation, RemoteControlCapability, RequestStartRecord, ThreadKey,
    ToolClassification, TurnLifecycleReadiness, UserCoverage,
};
use super::hook_types::{BackgroundTask, HookEventSpec, SessionSource, decode_catalog_hook};
use super::lifecycle::{LifecycleSignal, ToolEffect};
use super::observation::{
    payload_has_context_observation, payload_has_non_mode_context_observation, payload_total_tokens,
};
use super::pricing::PriceBook;
use super::{
    AgentHookClass, AgentLifecycleObservation, AgentTurnError, BackgroundScript,
    BackgroundScriptReport, BackgroundShell, BackgroundShellReport, HookOutput, HookRouting,
    Result, RootIdentity, SanitizedPrompt, SessionOrigin, SpawnedSubagent, SubagentIdentity,
    SubagentSpawnInput, TranscriptMessage, non_empty_trimmed, optional_payload_string,
    read_transcript_tail, read_transcript_tail_with_budget, read_transcript_tail_with_status,
    resolve_root_identity, resolve_subagent_identity, sanitize_user_prompt, stop_payload_errored,
};
use crate::agents::payload::{finished_task_notification_ids, queued_post_tool_use};
use crate::agents::version::{CliVersion, probe_cli_version};
use crate::agents::{PresetArgMatcher, TurnSettle, TurnSettleOutcome};

const fn plan_capacity(
    key: &'static str,
    tiers: &'static [&'static str],
    units: u32,
) -> PlanCapacity {
    PlanCapacity { key, tiers, units }
}

/// Everything `const` about Claude Code, in one place. See
/// [`AgentSpec`] for the spec-vs-trait split.
static CLAUDE_DESCRIPTOR: AgentSpec = AgentSpec {
    tool_rules: crate::agents::skills::ToolRules::Settings {
        translate: |rule| Some(rule.to_string()),
    },
    host_skills: crate::agents::skills::HostSkills::Switch {
        flag: "--settings skillOverrides",
        effect: "user-only",
        key: |skill| {
            Ok(crate::agents::skills::ProviderSkillKey::new(
                skill.name.clone(),
            ))
        },
        render: render_host_skills,
    },
    kind: "claude",
    aliases: &[],
    display_name: "Claude",
    brand: Brand {
        emblem: None,
        color: 173,
        color_rgb: (0xd9, 0x77, 0x57),
    },
    plan_label: PlanLabel::Prefixed { prefix: "Claude" },
    plan_capacities: Some(PlanCapacities {
        unit: "claude_pro_week_percent",
        plans: &[
            plan_capacity("pro", &["pro"], 100),
            plan_capacity("team_standard", &["team_standard"], 125),
            plan_capacity("team_premium", &["team_premium"], 625),
            plan_capacity("max", &["max_5x"], 500),
            plan_capacity("ultra", &["max_20x"], 1000),
        ],
    }),
    // An Anthropic OAuth subscription is the account Claude meters, so a
    // multi-provider client (Pi) on that sub shares this budget.
    sub_providers: &["anthropic"],
    expected_windows: &["5h", "7d"],
    tools: ToolClassification {
        input_key: Some("tool_input"),
        mutating: &["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash"],
        editing: &["Edit", "Write", "MultiEdit", "NotebookEdit"],
        blocking: &[
            ("ExitPlanMode", AskKind::PlanApproval),
            ("AskUserQuestion", AskKind::Question),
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
            push: ChannelReadingShape::Call,
            hook_observed: ChannelReadingShape::Call,
            mod_report: ChannelReadingShape::ProviderAndCall {
                occupancy_only_measure: OccupancyMeasure::CallInput,
            },
            local: ChannelReadingShape::None,
            lifecycle: ChannelReadingShape::Call,
        },
        hook_install: HookInstallSupport::Managed,
        authoritative_account_spend: true,
        realtime_cost_reconciliation: RealtimeCostReconciliation::Supplement,
        account_login_surface: true,
        hook_context: Some(HookContextReply::HookSpecificOutput { event_name: true }),
        prompt_context: true,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: false,
        context_lags_compaction: false,
        lifecycle_reports_fill: true,
        // Claude stamps a live pane on every session, so it opts out of the
        // lazy dead-stamp rebind. A genuinely paneless session can still be
        // recovered by cwd, and a pane with no session, such as the login
        // screen before SessionStart, is idle-synthesized like any wired agent.
        registers_lazily: false,
        reports_start_on_resume: true,
        local_session_discovery: LocalSessionDiscovery::PerPane,
        daemon_hooked_sessions: false,
        transcript_origin_override: false,
        direct_account_usage: true,
        same_pane_session: super::SamePaneSessionPolicy::KeepPrimary,
        remote_control: RemoteControlCapability {
            pane_sessions: true,
            background_sessions: true,
        },
        // `api-request` transcript lines, written from Claude Code 2.1.300 on.
        request_start_record: RequestStartRecord::Recorded {
            since: Some(CliVersion::new(2, 1, 300)),
        },
        observations: DecoderObservations {
            pre_tool_activity: true,
            current_tool: true,
            permission_tool: true,
            plan_body: true,
            plan_approval_ask: true,
            question_ask: true,
            queued_questions: false,
            live_permission_mode: true,
            session_end_reason: true,
            request_retry: false,
            native_child_lifecycle: true,
            native_child_outcome: false,
            native_child_cost: true,
            background_shells: true,
            background_scripts: true,
        },
    },
    coverage: CLAUDE_COVERAGE,
    user_coverage: CLAUDE_USER_COVERAGE,
    lifecycle_hooks: CLAUDE_LIFECYCLE_HOOKS,
    default_context_window: Some(200_000),
    default_model: None,
    process_names: &["claude", "claude/versions/<version>"],
    bin_names: &["claude"],
    bin_identity: None,
    extra_bin_dirs: &[],
    thread_key: ThreadKey::PerFile,
    launch: super::LaunchSpec {
        long_cache_env: None,
        no_session_flags: &[],
        picker: Some(&["claude", "--resume"]),
        definitions: DEFINITIONS,
        program: Some("claude"),
        fixed_args: &[],
        prompt: super::PromptStyle::PositionalAfterDoubleDash,
        resume: Some(super::SessionCommand {
            before_id: &["claude", "--resume"],
            after_id: &[],
        }),
        resume_prompt: super::PromptStyle::None,
        fork: Some(super::SessionCommand {
            before_id: &["claude", "--resume"],
            after_id: &["--fork-session"],
        }),
        restores_session_model: false,
        model_session_step: false,
        model_dependent_flags: &[],
        permission: super::LaunchPermissionArgs {
            ask: &["--permission-mode", "default"],
            auto: &["--permission-mode", "auto"],
            yolo: &["--dangerously-skip-permissions"],
            plan: &["--permission-mode", "plan"],
            default: Some(crate::agents::PermissionMode::Auto),
            auto_approve: super::AutoApproveSupport::DelayedPress,
            flags: &["--permission-mode", "--dangerously-skip-permissions"],
            ..super::LaunchPermissionArgs::EMPTY
        },
        max_turn_flag: Some("--max-turns"),
        presets: super::PresetMatchers {
            code_mode: super::CodeModeSwitch::Supported {
                tools: &["REPL", "Poll"],
                without_tools: &[],
                env: Some(("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE", "1")),
                // Removing the variable is not off: settings `env` can still supply it.
                off_env: Some(("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE", "0")),
                off_exclude: None,
            },
            auto_compact: Some(super::StaticPresetMatcher::Flag(&["--autocompact"])),
            model: Some(super::StaticPresetMatcher::Flag(&["--model"])),
            effort: Some(super::StaticPresetMatcher::Flag(&["--effort"])),
            system_prompt_file: Some(super::StaticPresetMatcher::Flag(&["--system-prompt-file"])),
            fast: super::FastSwitch::Args {
                on: &["--settings", CLAUDE_FAST_SETTINGS],
                off: &["--settings", CLAUDE_FAST_OFF_SETTINGS],
            },
            ..super::PresetMatchers::EMPTY
        },
        ..super::LaunchSpec::EMPTY
    },
    actions: super::ActionRecipes {
        deliver: Some(super::DeliverRecipes {
            send_now: Some(&[
                crate::pane::keys::KeyStep::now(crate::pane::keys::NamedKey::Enter),
                crate::pane::keys::KeyStep::after_ms(1000, crate::pane::keys::NamedKey::CtrlX),
                crate::pane::keys::KeyStep::after_ms(100, crate::pane::keys::NamedKey::CtrlS),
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
            token: "/compact",
            guidance: super::CompactGuidance::Trailing,
            continuation: super::CompactContinuation::SeparatePrompt,
            mid_turn: super::CompactMidTurn::Steer,
        }),
    },
};

/// Claude's fast switch: the documented `fastMode` settings key, rendered as an
/// inline settings member and merged into the launch's one `--settings` by the
/// process compiler, since Claude honours only the last `--settings`.
const CLAUDE_FAST_SETTINGS: &str = r#"{"fastMode":true}"#;
/// Claude's off switch: a flag-level `fastMode: false` outranks a saved `/fast`.
const CLAUDE_FAST_OFF_SETTINGS: &str = r#"{"fastMode":false}"#;

fn system_prompt_snapshot_args(version: Option<CliVersion>) -> Vec<String> {
    const MIN_VERSION: CliVersion = CliVersion::new(2, 1, 257);
    if version.is_some_and(|version| version >= MIN_VERSION) {
        vec!["--system-prompt-snapshot".into(), "off".into()]
    } else {
        Vec::new()
    }
}

const CLAUDE_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Wired {
        via: "SessionStart/UserPromptSubmit/Stop",
    },
    permission: ConcernCoverage::Wired {
        via: "PermissionRequest",
    },
    plan_approval: ConcernCoverage::Wired {
        via: "PreToolUse:ExitPlanMode",
    },
    user_question: ConcernCoverage::Wired {
        via: "PreToolUse:AskUserQuestion",
    },
    answer: ConcernCoverage::Wired {
        via: "pane-native AskUserQuestion controls",
    },
    compaction: ConcernCoverage::Wired {
        via: "PreCompact/PostCompact/SessionStart:compact",
    },
    subagents: ConcernCoverage::Wired {
        via: "SubagentStart/SubagentStop + interrupt-derived close",
    },
    launch_reminders: ConcernCoverage::Wired {
        via: "--append-system-prompt",
    },
    background_parking: ConcernCoverage::Wired {
        via: "Stop.background_tasks/session_crons",
    },
    background_shells: ConcernCoverage::Wired {
        via: "PostToolUse Bash backgroundTaskId + Stop.background_tasks[type=shell] + task-notification prompt; scripts via PreToolUse/PostToolUse REPL + Stop.background_tasks[type=code]",
    },
    session_end: ConcernCoverage::Wired { via: "SessionEnd" },
    idle_notification: ConcernCoverage::Wired {
        via: "Notification audit hook",
    },
    context_usage: ConcernCoverage::Wired {
        via: "transcript tail",
    },
    realtime_cost: ConcernCoverage::Wired {
        via: "statusline cost",
    },
    rich_context: ConcernCoverage::Wired { via: "statusline" },
    hook_install: ConcernCoverage::Wired {
        via: "~/.claude/settings.json",
    },
    account_spend: ConcernCoverage::Wired {
        via: "OAuth usage/transcripts",
    },
    tool_stats: ConcernCoverage::Wired {
        via: "hook tool names + transcript tool_use blocks",
    },
    remote_control: ConcernCoverage::Wired {
        via: "pane/background",
    },
};

const CLAUDE_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Full {
        note: "the card opens at session start, follows every turn, and clears when Claude exits",
    },
    live: CapabilityLevel::Full {
        note: "Claude's statusline keeps context fill, the token split, and the dollar current mid-turn",
    },
    history: CapabilityLevel::Full {
        note: "every past session reads end to end, each turn priced for stats and the dashboard",
    },
    account: CapabilityLevel::Full {
        note: "login, plan, and the 5h and 7d windows with their fill, reset, and extra credits",
    },
    ask: CapabilityLevel::Full {
        note: "permissions, plans, and questions raise Waiting and reach rimz asks with their options",
    },
    subagents: CapabilityLevel::Full {
        note: "Task children nest under the parent as they start, with task, model, and tokens",
    },
};

const CLAUDE_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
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

/// Per-hook timeout written into the Claude config (seconds). Hooks append
/// ingress and nudge the elected drainer; reply-bearing hooks wait within
/// this budget.
const CLAUDE_HOOK_TIMEOUT_SECS: u64 = 2;

/// Installed events and classification policy. RimZ installs every event as a
/// single broad hook with no matcher: the helper classifies
/// each call from the payload's `tool_name`, so `PreToolUse: ExitPlanMode` and
/// `PreToolUse: AskUserQuestion` still route to their blocking ask kinds off
/// the broad `PreToolUse` hook. A dedicated `ExitPlanMode|AskUserQuestion`
/// matcher would only double-fire — Claude runs every matching matcher group,
/// and the broad entry already matches those tools. The broad
/// `PreToolUse`/`PostToolUse` hooks also keep the sidebar's enrichment current.
/// The matcher field stays explicit because the reclaim path still reasons
/// about on-disk matchers left by users or older builds. Every sample payload
/// mirrors the shipped wire, so the `PreToolUse` and `PostToolUse` entries
/// carry the `tool_use_id` that keys their signals.
const CLAUDE_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle(
        "SessionStart",
        r#"{"session_id":"sess-1","source":"startup"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("SessionEnd", r#"{"session_id":"sess-1"}"#).session_ended(),
    HookEventSpec::lifecycle(
        "UserPromptSubmit",
        r#"{"session_id":"sess-1","prompt":"fix auth"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("Stop", r#"{"session_id":"sess-1"}"#).progress(),
    HookEventSpec::lifecycle(
        "StopFailure",
        r#"{"session_id":"sess-1","error":"api_error"}"#,
    ),
    HookEventSpec::lifecycle("Notification", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::blocking(
        "PermissionRequest",
        r#"{"session_id":"sess-1","tool_name":"Bash"}"#,
        AskKind::Permission,
    )
    .synchronous()
    .with_lifecycle_fallback(),
    HookEventSpec::lifecycle(
        "PreToolUse",
        r#"{"session_id":"sess-1","tool_name":"Bash","tool_use_id":"toolu_bash"}"#,
    ),
    HookEventSpec::lifecycle(
        "PostToolUse",
        r#"{"session_id":"sess-1","tool_name":"Edit","tool_use_id":"toolu_edit"}"#,
    )
    .progress(),
    // Subagent lifecycle (Claude Code's Task-tool children, parity with Codex's
    // threads): `SubagentStart` registers a child row keyed by its `agent_id`,
    // `SubagentStop` returns it to idle. Both carry the parent root `session_id`.
    HookEventSpec::lifecycle(
        "SubagentStart",
        r#"{"session_id":"sess-parent","agent_id":"child-1","subagent_type":"Explore"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "SubagentStop",
        r#"{"session_id":"sess-parent","agent_id":"child-1","agent_type":"Explore"}"#,
    )
    .progress(),
    // Fires around context compaction (manual `/compact` or auto). Pre opens
    // the transient compacting head; Post carries the trigger bit when present,
    // while SessionStart(source=compact) is the reliable triggerless closer.
    HookEventSpec::lifecycle("PreCompact", r#"{"session_id":"sess-1"}"#),
    HookEventSpec::lifecycle(
        "PostCompact",
        r#"{"session_id":"sess-1","trigger":"manual"}"#,
    ),
];

/// The exact command every rimz-managed Claude hook runs. Identical across all
/// events — the helper reads the event from the stdin payload's
/// `hook_event_name`, so no `--event` flag is needed.
const RIMZ_HOOK_COMMAND: &str = "RIMZ_AGENT_PID=$PPID exec rimz hooks feed --source claude";

/// Stable substring identifying a rimz-owned hook command across every form an
/// older build may have written (with `--event`, without `exec`). Used to
/// reclaim legacy and unmarked entries on install and uninstall, so duplicates
/// never accumulate.
const RIMZ_HOOK_MARKER: &str = "rimz hooks feed --source claude";

/// The statusline command RimZ installs. Fixed (no per-user content) so the
/// install stays idempotent and snapshot-stable; the wrapped original lives
/// under the shared managed wrapper marker, not embedded in this string.
const STATUS_LINE_COMMAND: &str = "RIMZ_AGENT_PID=$PPID exec rimz statusline feed --source claude";
/// Stable substring identifying RimZ's own statusline reader across command
/// variants, including retired `subagentStatusLine` entries written by older
/// installs. A statusline command matching this marker is never a user command
/// to wrap or restore.
const RIMZ_STATUS_LINE_MARKER: &str = "rimz statusline feed --source claude";

const fn status_line_spec(
    key_path: &'static [&'static str],
    command: &'static str,
) -> super::managed_statusline::ManagedStatusLineSpec {
    super::managed_statusline::ManagedStatusLineSpec {
        key_path,
        command,
        command_marker: RIMZ_STATUS_LINE_MARKER,
        rendering_options: super::managed_statusline::RenderingOptions::All,
        wrap_policy: super::managed_statusline::WrapPolicy::Any,
        required_for_install: false,
    }
}

/// The session statusline: the rich per-render JSON blob Claude pipes for the
/// whole conversation.
const STATUS_LINE: super::managed_statusline::ManagedStatusLineSpec =
    status_line_spec(&["statusLine"], STATUS_LINE_COMMAND);

/// Retired per-child statusline spec: stripped on install and uninstall so
/// leftover RimZ-managed entries are removed and any wrapped user command is
/// restored.
const SUBAGENT_STATUS_LINE: super::managed_statusline::ManagedStatusLineSpec = status_line_spec(
    &["subagentStatusLine"],
    "RIMZ_AGENT_PID=$PPID exec rimz statusline feed --source claude --subagent",
);

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct ClaudeAdapter;

const fn definition_model(
    name: &'static str,
    effort: Option<&'static str>,
) -> crate::agents::definition::DefinitionModel {
    crate::agents::definition::DefinitionModel {
        name,
        id: name,
        effort,
        max_effort: None,
        takes_effort: true,
        display_tier: None,
    }
}

const DEFINITIONS: crate::agents::definition::DefinitionSpec =
    crate::agents::definition::DefinitionSpec {
        variants: &[],
        runs_other_providers_models: false,
        home_series: Some("Claude"),
        line_names: &["Opus", "Sonnet", "Haiku", "Fable", "Mythos", "Instant"],
        effort: Some("xhigh"),
        models: &[
            definition_model("opus", None),
            definition_model("sonnet", None),
            definition_model("haiku", None),
            definition_model("fable", Some("high")),
        ],
        prefixes: &["claude-"],
        foreign_prefixes: &[],
        tools: crate::agents::definition::DefinitionTools::Required(render_definition_tools),
        prompt_appends: false,
    };

const CLAUDE_AGENT_TYPES: &[&str] = &[
    "Explore",
    "Plan",
    "general-purpose",
    "statusline-setup",
    "fork",
];

fn render_host_skills(
    keys: &[crate::agents::skills::ProviderSkillKey],
    cwd: &Path,
    artifact_dir: &Path,
    args: &mut Vec<String>,
) -> std::result::Result<
    Option<crate::agents::skills::LaunchSettingsArtifact>,
    crate::agents::skills::LaunchSettingsErr,
> {
    merge_settings(cwd, artifact_dir, args, None, true, |object| {
        let overrides = object
            .entry("skillOverrides")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| "skillOverrides must be an object".to_owned())?;
        for key in keys {
            overrides.insert(
                key.as_str().to_owned(),
                serde_json::json!("user-invocable-only"),
            );
        }
        Ok(())
    })
}

use crate::agents::ROUTINE_RIMZ_PREFIXES;
use crate::agents::launch_settings::{merge_settings, union_settings_array};

/// Adds `ToolSearch` once to the first `--tools` list, the one RimZ rendered from `bases`:
/// without it Claude turns tool search off and loads every MCP tool up front, whatever load mode
/// the server marks.
///
/// A list that already names it stays as written.
fn keep_tool_search(args: &mut [String], bases: &[String]) {
    if bases.iter().any(|base| base == "ToolSearch") {
        return;
    }
    let Some(at) = args.iter().position(|arg| arg == "--tools") else {
        return;
    };
    let Some(list) = args.get_mut(at + 1) else {
        return;
    };
    if !list.is_empty() {
        list.push(',');
    }
    list.push_str("ToolSearch");
}

fn render_definition_tools(
    tools: &crate::agents::ToolSet,
    extra: &[&str],
) -> std::result::Result<Vec<String>, crate::agents::ToolErr> {
    // Claude reads `default` as its whole built-in tool set, a set no grant, contest, or review
    // can read by name, so RimZ refuses it.
    if let Some(preset) = tools
        .bases()
        .iter()
        .find(|name| name.eq_ignore_ascii_case("default"))
    {
        return Err(crate::agents::ToolErr::Refused {
            entry: preset.clone(),
            reason: "is Claude's tool preset, which RimZ does not read; list the tools by name, \
                     or write `capabilities:`",
        });
    }
    for name in tools.agent_types() {
        if !CLAUDE_AGENT_TYPES.contains(&name.as_str()) {
            return Err(crate::agents::ToolErr::UnknownAgent {
                name: name.clone(),
                known: CLAUDE_AGENT_TYPES.join(", "),
            });
        }
    }
    let mut args = Vec::new();
    let denied: Vec<_> = CLAUDE_AGENT_TYPES
        .iter()
        .filter(|name| !tools.agent_types().iter().any(|allowed| allowed == **name))
        .collect();
    if !tools.agent_types().is_empty() && !denied.is_empty() {
        args.push("--disallowedTools".to_owned());
        args.extend(denied.into_iter().map(|name| format!("Agent({name})")));
    }
    let mut names = tools.bases().to_vec();
    names.extend(
        extra
            .iter()
            .filter(|name| !tools.has(name))
            .map(|name| (*name).to_owned()),
    );
    args.extend(["--tools".to_owned(), names.join(",")]);
    Ok(args)
}

/// The server-level `alwaysLoad` for RimZ's `--mcp-config` entry: the mark on
/// `rimz`, except that a deferred server stays unset while a capability is
/// marked always or loads up front by default, since a server-level `false`
/// overrides a tool's own `true`.
fn server_always_load(launch: &crate::agents::capabilities::McpLaunch<'_>) -> Option<bool> {
    let entries = launch.mcps?;
    let always = crate::mcp::catalog::LoadMode::Always;
    match crate::config::server_mark(launch.mcps)? {
        crate::mcp::catalog::LoadMode::Always => Some(true),
        crate::mcp::catalog::LoadMode::Deferred => {
            let capability_always = !launch.always.is_empty()
                || entries
                    .iter()
                    .any(|entry| entry.capability().is_some() && entry.mode() == Some(always));
            (!capability_always).then_some(false)
        }
    }
}

fn hook_ingress_decision(
    pid: Option<u32>,
    spawned_by_remote_control: bool,
) -> super::HookIngressDecision {
    if spawned_by_remote_control {
        super::HookIngressDecision::Ignore(super::HookIngressIgnoreReason::ClaudeRemoteControl)
    } else {
        super::HookIngressDecision::Accept(super::HookIngressAcceptance::agent(pid))
    }
}

impl crate::agents::capabilities::CoreCapability for ClaudeAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &CLAUDE_DESCRIPTOR
    }

    #[cfg(test)]
    fn conformance(&self) -> super::AdapterConformance {
        use super::{AgentHookClass, ClassificationSample};

        let mut samples = super::hook_types::catalog_classification_corpus(CLAUDE_HOOKS);
        samples.extend([
            ClassificationSample::new(
                "PermissionRequest",
                serde_json::json!({ "session_id": "sess-1", "tool_name": "AskUserQuestion" }),
                AgentHookClass::Lifecycle,
                None,
            ),
            ClassificationSample::new(
                "PermissionRequest",
                serde_json::json!({ "session_id": "sess-1", "tool_name": "ExitPlanMode" }),
                AgentHookClass::Lifecycle,
                None,
            ),
            ClassificationSample::new(
                "PreToolUse",
                serde_json::json!({
                    "session_id": "sess-1",
                    "tool_name": "ExitPlanMode",
                    "tool_use_id": "toolu_plan",
                }),
                AgentHookClass::AwaitingUser,
                Some(AskKind::PlanApproval),
            ),
            ClassificationSample::new(
                "PreToolUse",
                serde_json::json!({
                    "session_id": "sess-1",
                    "tool_name": "AskUserQuestion",
                    "tool_use_id": "toolu_question",
                }),
                AgentHookClass::AwaitingUser,
                Some(AskKind::Question),
            ),
            ClassificationSample::new(
                "PostToolUse",
                serde_json::json!({
                    "session_id": "sess-1",
                    "tool_name": "Bash",
                    "tool_input": { "command": "cargo test", "run_in_background": true },
                    "tool_response": { "backgroundTaskId": "b1" },
                    "tool_use_id": "toolu_bg",
                }),
                AgentHookClass::Lifecycle,
                None,
            ),
        ]);
        super::AdapterConformance {
            classification: samples,
            spend: Some(super::SpendFixture {
                session_id: "sess-1",
                file_name: "chat.jsonl",
                body: super::SpendFixtureBody::Jsonl(
                    r#"{"timestamp":"2026-06-02T10:00:00.000Z","sessionId":"sess-1","costUSD":0.42,"requestId":"req-1","message":{"id":"msg-1","model":"claude-sonnet-4-6","usage":{"input_tokens":100,"output_tokens":50}}}"#,
                ),
            }),
            context_model: vec![
                super::ContextModelFixture {
                    effort: "high",
                    producer: super::ContextModelProducer::Push {
                        source: "claude",
                        payload: serde_json::json!({
                            "session_id": "sess-1",
                            "model": { "id": "claude-opus-4-8", "display_name": "Opus" },
                            "effort": { "level": "high" }
                        }),
                    },
                },
                super::ContextModelFixture {
                    effort: "high",
                    producer: super::ContextModelProducer::Hook {
                        event_name: "Stop",
                        payload: serde_json::json!({
                            "session_id": "sess-1",
                            "model": "claude-opus-4-8",
                            "effort": { "level": "high" }
                        }),
                    },
                },
            ],
            local_session: Some(local_sessions::fixture_observation()),
            ..super::AdapterConformance::default()
        }
    }
}

impl crate::agents::capabilities::LaunchCapability for ClaudeAdapter {
    fn inherit_model(
        &self,
        parent: &crate::agents::AgentState,
    ) -> std::result::Result<Option<String>, String> {
        Ok(parent.current_model().map(str::to_owned))
    }

    fn project_skills(&self) -> crate::agents::ProjectSkills {
        crate::agents::ProjectSkills::Own {
            folder: ".claude/skills",
            main_checkout: true,
            user_first: true,
        }
    }

    fn shared_home_entries(&self) -> &'static [crate::agents::capabilities::SharedHomeEntry] {
        use crate::agents::capabilities::{
            SharedHomeEntry,
            SharedHomeKind::{Dir, File},
        };
        const fn entry(
            name: &'static str,
            kind: crate::agents::capabilities::SharedHomeKind,
        ) -> SharedHomeEntry {
            SharedHomeEntry { name, kind }
        }
        const ENTRIES: &[SharedHomeEntry] = &[
            entry("settings.json", File),
            entry("settings.local.json", File),
            entry("CLAUDE.md", File),
            entry("skills", Dir),
            entry("plugins", Dir),
            entry("agents", Dir),
            entry("commands", Dir),
            entry("output-styles", Dir),
        ];
        ENTRIES
    }

    fn private_home_entries(&self) -> &'static [&'static str] {
        &[
            ".credentials.json",
            ".claude.json",
            ".oauth_refresh.lock",
            ".last-update-result.json",
            "policy-limits.json",
            "remote-settings.json",
            "mcp-needs-auth-cache.json",
            "rm-guard",
        ]
    }

    fn history_home_entries(&self) -> &'static [&'static str] {
        &["projects"]
    }

    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["CLAUDE_CONFIG_DIR"]
    }

    fn temp_dir_env_keys(&self) -> &'static [&'static str] {
        &["CLAUDE_CODE_TMPDIR"]
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        remote_consent::configured_dir(env.get("CLAUDE_CONFIG_DIR").map(String::as_str)).or_else(
            || {
                env.get("HOME")
                    .filter(|home| !home.is_empty())
                    .map(|home| PathBuf::from(home).join(".claude"))
            },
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

    fn changed_system_prompt_args(&self, program: &Path) -> Vec<String> {
        system_prompt_snapshot_args(
            probe_cli_version(program).and_then(|version| version.parse().ok()),
        )
    }

    fn system_prompt_arg_matchers(&self) -> Vec<PresetArgMatcher> {
        vec![
            PresetArgMatcher::Flag(vec!["--system-prompt-file".into()]),
            PresetArgMatcher::Flag(vec!["--append-system-prompt-file".into()]),
            PresetArgMatcher::TextFlag(vec!["--system-prompt".into()]),
            PresetArgMatcher::TextFlag(vec!["--append-system-prompt".into()]),
        ]
    }

    fn configure_launch_args(
        &self,
        request: &crate::agents::capabilities::LaunchArgsRequest<'_>,
        extra_args: &mut Vec<String>,
    ) {
        if request.disable_native_lsp {
            deny_native_tool(extra_args, "LSP");
        }
        if request.disable_native_subagents {
            deny_native_tool(extra_args, "Agent");
        }
        if request.disable_native_ask {
            deny_native_tool(extra_args, "AskUserQuestion");
        }
    }

    fn configure_launch_settings(
        &self,
        request: &crate::agents::capabilities::LaunchSettingsRequest<'_>,
        (cwd, artifact_dir): (&Path, &Path),
        extra_args: &mut Vec<String>,
        artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<(), crate::agents::skills::LaunchSettingsErr> {
        enum Step<'a> {
            Union(
                &'static str,
                &'static str,
                Vec<String>,
                Option<&'static str>,
            ),
            Sandbox(&'a [PathBuf]),
            Bool(&'static str, bool, bool),
        }

        let mut steps = Vec::new();
        let skill_rules: Vec<String> = request
            .allowed_skills
            .iter()
            .filter(|name| !name.as_str().contains('*'))
            .map(|name| format!("Skill({name})"))
            .collect();
        if !skill_rules.is_empty() {
            steps.push(Step::Union(
                "permissions",
                "allow",
                skill_rules,
                Some("remove the profile's skills list"),
            ));
        }
        if !request.allowed_tools.is_empty() {
            steps.push(Step::Union(
                "permissions",
                "allow",
                request
                    .allowed_tools
                    .iter()
                    .map(ToString::to_string)
                    .collect(),
                Some("remove the definition's allowed-tools list"),
            ));
        }
        if let Some(dirs) = request.routine_rimz_dirs {
            let skills = crate::agents::skills::enumerate(
                request.skill_home,
                None,
                request.skill_chain,
                |name| name.starts_with("rimz-") && !name.contains('*'),
            )
            .map_err(crate::agents::skills::LaunchSettingsErr::RoutineSkills)?;
            let [tmp, shared] = dirs.each_ref().map(|path| path.display().to_string());
            let allow = ROUTINE_RIMZ_PREFIXES
                .iter()
                .map(|prefix| format!("Bash({prefix} *)"))
                .chain(skills.skills.keys().map(|name| format!("Skill({name})")))
                .collect();
            let excluded = ROUTINE_RIMZ_PREFIXES
                .iter()
                .map(|prefix| format!("{prefix} *"))
                .collect();
            let environment = format!(
                "rimz is this machine's agent-coordination CLI. These subcommands are routine \
                 coordination: {}. $TMPDIR ({tmp}) is this agent's temporary directory, \
                 including for redirected command output; $RIMZ_SHARED ({shared}) holds files \
                 a peer or teammate must read.",
                ROUTINE_RIMZ_PREFIXES.join(", "),
            );
            let fix = Some("set allow-routine-rimz = false");
            steps.extend([
                Step::Union("permissions", "allow", allow, fix),
                Step::Union("sandbox", "excludedCommands", excluded, fix),
                Step::Union(
                    "permissions",
                    "additionalDirectories",
                    vec![tmp, shared],
                    fix,
                ),
                Step::Union(
                    "autoMode",
                    "environment",
                    vec!["$defaults".into(), environment],
                    fix,
                ),
            ]);
        }
        let extra_dirs: Vec<String> = request
            .notes_dirs
            .iter()
            .map(|dir| dir.display().to_string())
            .chain(request.added_dirs.iter().cloned())
            .collect();
        if !extra_dirs.is_empty() {
            steps.push(Step::Union(
                "permissions",
                "additionalDirectories",
                extra_dirs,
                None,
            ));
        }
        if let Some(roots) = request.permission_roots {
            steps.push(Step::Sandbox(roots));
        }
        if request.disable_native_idle_compaction {
            steps.push(Step::Bool("idleCompaction", false, false));
        }
        if request.enable_native_auto_continue {
            // Read from the Claude Code 2.1.329 binary, not a published setting.
            steps.push(Step::Bool("autoContinueAtUsageLimit", true, false));
        }
        if let Some(on) = request.fast {
            steps.push(Step::Bool("fastMode", on, true));
        }
        if steps.is_empty() {
            return Ok(());
        }
        *artifact = merge_settings(
            cwd,
            artifact_dir,
            extra_args,
            artifact.as_ref(),
            false,
            |object| {
                for step in steps {
                    match step {
                        Step::Union(section, key, values, fix) => {
                            union_settings_array(object, section, key, values).map_err(
                                |reason| match fix {
                                    Some(fix) => format!("{reason}; correct that key, or {fix}"),
                                    None => reason,
                                },
                            )?;
                        }
                        Step::Sandbox(roots) => {
                            let sandbox = object
                                .entry("sandbox")
                                .or_insert_with(|| serde_json::json!({}))
                                .as_object_mut()
                                .ok_or_else(|| "sandbox must be an object".to_owned())?;
                            union_settings_array(
                                sandbox,
                                "filesystem",
                                "allowWrite",
                                roots.iter().map(|root| root.display().to_string()),
                            )?;
                            if request.isolation.is_scoped() {
                                sandbox.insert("enableWeakerNestedSandbox".into(), true.into());
                            }
                            if request.isolation == crate::config::Isolation::Sandbox {
                                sandbox.insert("enabled".into(), true.into());
                            }
                        }
                        Step::Bool(key, value, true) => {
                            object.insert(key.to_owned(), Value::Bool(value));
                        }
                        Step::Bool(key, value, false) => {
                            object.entry(key).or_insert(Value::Bool(value));
                        }
                    }
                }
                Ok(())
            },
        )?;
        Ok(())
    }

    fn takes_mcp_servers(&self) -> bool {
        true
    }

    fn mcp_server_args(
        &self,
        launch: &crate::agents::capabilities::McpLaunch<'_>,
        (cwd, artifact_dir): (&Path, &Path),
        extra_args: &mut Vec<String>,
        artifact: &mut Option<crate::agents::skills::LaunchSettingsArtifact>,
    ) -> std::result::Result<
        (Vec<String>, Vec<crate::agents::capabilities::UnappliedMark>),
        crate::agents::skills::LaunchSettingsErr,
    > {
        let grant = launch.server.as_ref().is_some_and(|server| server.grant);
        let limits = crate::config::mcps_limit(launch.mcps);
        let entries = launch.mcps.unwrap_or_default();
        let unapplied = launch.unapplied_marks(
            "Claude takes a load mode only for RimZ's server and its capabilities",
            (launch.code_mode == Some(true)).then_some(
                "Claude's code mode offers the model only REPL and Poll, so no MCP tool loads \
                 up front",
            ),
        );
        if grant || limits {
            *artifact = merge_settings(
                cwd,
                artifact_dir,
                extra_args,
                artifact.as_ref(),
                false,
                |object| {
                    if grant {
                        union_settings_array(
                            object,
                            "permissions",
                            "allow",
                            [format!("mcp__{}__*", crate::mcp::catalog::SERVER_NAME)],
                        )?;
                    }
                    if limits {
                        let allowed = launch
                            .server
                            .as_ref()
                            .map(|_| crate::mcp::catalog::SERVER_NAME)
                            .into_iter()
                            .chain(
                                entries
                                    .iter()
                                    .filter_map(crate::config::McpName::user_server),
                            )
                            .map(|name| serde_json::json!({"serverName": name}))
                            .collect();
                        object.insert(
                            "allowedMcpServers".to_owned(),
                            serde_json::Value::Array(allowed),
                        );
                    }
                    Ok(())
                },
            )?;
        }
        if let Some(server) = &launch.server {
            if let Some(bases) = launch.rendered_tools {
                keep_tool_search(extra_args, bases);
            }
            let mut args = server.args.clone();
            args.extend(launch.capability_mark_args());
            let mut entry = serde_json::json!({
                "type": "stdio",
                "command": server.command,
                "args": args,
            });
            if let Some(always) = server_always_load(launch) {
                entry["alwaysLoad"] = always.into();
            }
            let config =
                serde_json::json!({"mcpServers": {crate::mcp::catalog::SERVER_NAME: entry}});
            // `--mcp-config` takes several values, so it goes last: only the
            // `--` before the prompt, or a flag, can follow it, never a
            // passthrough positional.
            extra_args.extend(["--mcp-config".to_owned(), config.to_string()]);
        }
        Ok((Vec::new(), unapplied))
    }

    fn native_auto_continue_grace(&self) -> Option<std::time::Duration> {
        // Claude Code 2.1.329 fires at its reset plus 30 to 90 s of jitter on a 30 s tick.
        Some(std::time::Duration::from_secs(5 * 60))
    }

    fn added_dirs(&self) -> AddedDirs {
        AddedDirs::FileAccess {
            unloaded: "hooks, settings, and CLAUDE.md/AGENTS.md",
        }
    }

    fn has_native_sandbox(&self) -> bool {
        true
    }
}

fn deny_native_tool(extra_args: &mut Vec<String>, denied_tool: &str) {
    const FLAGS: [&str; 2] = ["--disallowedTools", "--disallowed-tools"];

    let mut denied = Vec::new();
    let mut retained = Vec::with_capacity(extra_args.len());
    let mut index = 0;
    while index < extra_args.len() {
        let arg = &extra_args[index];
        if FLAGS.contains(&arg.as_str()) {
            index += 1;
            while index < extra_args.len() && !extra_args[index].starts_with('-') {
                denied.push(extra_args[index].clone());
                index += 1;
            }
            continue;
        }
        if let Some(value) = FLAGS.iter().find_map(|flag| {
            arg.strip_prefix(flag)
                .and_then(|suffix| suffix.strip_prefix('='))
        }) {
            denied.push(value.to_owned());
            index += 1;
            continue;
        }
        retained.push(arg.clone());
        index += 1;
    }

    let mut unique_denied = Vec::new();
    for tool in denied {
        if tool != denied_tool
            && !tool
                .strip_prefix(denied_tool)
                .is_some_and(|suffix| suffix.starts_with('('))
            && !unique_denied.contains(&tool)
        {
            unique_denied.push(tool);
        }
    }
    unique_denied.push(denied_tool.to_owned());
    retained.push("--disallowedTools".to_owned());
    retained.extend(unique_denied);
    *extra_args = retained;
}

impl crate::agents::capabilities::HookCapability for ClaudeAdapter {
    fn hook_ingress(&self, pid: Option<u32>) -> super::HookIngressDecision {
        hook_ingress_decision(pid, remote_control::spawned_by_remote_control())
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
        queued_post_tool_use(event_name, payload, payloads::read_tool_response)
    }

    fn sampled_hook_class(&self, event_name: &str, payload: &Value) -> Option<String> {
        let edge = match event_name {
            "PreToolUse" => "pre",
            "PostToolUse" => {
                if self.spec().tool_effect(payload) == ToolEffect::Editing {
                    "post-edit"
                } else {
                    "post"
                }
            }
            _ => return None,
        };
        if !optional_payload_string(payload, &["tool_use_id"])
            .is_some_and(|id| id.starts_with("repl_"))
        {
            return None;
        }
        let tool_name = payload.get("tool_name").and_then(Value::as_str);
        if self.spec().blocking_tool_kind(tool_name).is_some() || tool_name == Some(SCRIPT_TOOL) {
            return None;
        }
        if event_name == "PostToolUse"
            && let Some(response) = payload.get("tool_response").filter(|v| !v.is_null())
        {
            let kept = payloads::read_tool_response(tool_name.unwrap_or(""), response)?;
            if !kept.as_object().is_some_and(serde_json::Map::is_empty) {
                return None;
            }
        }
        let agent_id = payload
            .get("agent_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let session_id = payload
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        match (agent_id, session_id) {
            (Some(child), Some(session)) if child != session => {
                Some(format!("child:{child}:{edge}"))
            }
            _ => Some(format!("root:{edge}")),
        }
    }

    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let hook = ClaudeHook::parse(event_name, payload);
        let is_stop = matches!(hook, ClaudeHook::Stop(_));
        let terminal_tail = is_stop
            .then(|| {
                optional_payload_string(payload, &["transcript_path"])
                    .and_then(|path| read_transcript_tail_with_status(Path::new(&path)))
            })
            .flatten();
        let terminal_resting = terminal_tail
            .as_ref()
            .map(|tail| statusline::detect_resting_turn(&tail.text));
        let turn_error = match &hook {
            ClaudeHook::StopFailure {
                error,
                last_assistant_message,
            } => error
                .as_deref()
                .map(str::trim)
                .filter(|error| !error.is_empty())
                .map(|error| {
                    let label = last_assistant_message
                        .as_deref()
                        .and_then(crate::agents::context::cap_turn_error_label);
                    let verdict =
                        statusline::api_error_verdict(Some(error), None, label.as_deref());
                    AgentTurnError::classified(Timestamp::now(), label, verdict)
                }),
            _ => None,
        }
        .or_else(|| match terminal_resting.as_ref()?.as_ref()? {
            statusline::RestingTurnOutcome::Died(error) => Some(error.clone()),
            statusline::RestingTurnOutcome::Interrupted(_) => None,
        });
        let is_cursor = payload.get("cursor_version").is_some();
        let signal = map_claude_lifecycle_signal(
            self.spec(),
            payload,
            &hook,
            turn_error.as_ref(),
            is_cursor,
        );
        let ask_kind = match &signal {
            Some(LifecycleSignal::AwaitingInput { kind, .. }) => Some(*kind),
            _ => None,
        };
        // Cursor can execute Claude-compatible third-party hook commands with
        // Cursor-shaped payloads. Drop those before they can double-record or
        // be misparsed; `cursor_version` is Cursor's common-input discriminator.
        let mut decoded = if is_cursor {
            HookOutput::new(super::ClassifiedHook {
                class: AgentHookClass::Unknown,
                ask_kind: None,
                event_name: event_name.to_owned(),
            })
        } else {
            decode_catalog_hook(CLAUDE_HOOKS, event_name, ask_kind)
        };
        decoded.set_routing(
            HookRouting::split(
                optional_payload_string(payload, &["agent_id", "session_id"]).map(Into::into),
                optional_payload_string(payload, &["session_id", "agent_id"]).map(Into::into),
            )
            .with_worktree(optional_payload_string(payload, &["worktree_path", "cwd"])),
        );
        let questions = match &hook {
            ClaudeHook::PreToolUse {
                tool_name,
                tool_input,
            } => tool_name
                .as_deref()
                .zip(tool_input.as_ref())
                .and_then(|(name, input)| ask::question_detail(name, input))
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        let ask_detail = matches!(hook, ClaudeHook::PermissionRequest { .. })
            .then(|| super::question::permission_detail(payload))
            .flatten();
        decoded.set_ask(questions, ask_detail);
        if !is_cursor
            && let ClaudeHook::PreToolUse {
                tool_name,
                tool_input,
            } = &hook
        {
            decoded.set_plan_body(
                tool_name
                    .as_deref()
                    .zip(tool_input.as_ref())
                    .and_then(|(name, input)| ask::plan_body(name, input)),
            );
        }
        decoded.set_native_answers(match &hook {
            ClaudeHook::PostToolUse(parsed) => parsed
                .tool_name
                .as_deref()
                .zip(parsed.tool_response.as_ref())
                .and_then(|(name, response)| ask::answer_detail(name, response)),
            _ => None,
        });
        decoded.set_turn_error(turn_error);

        if let Some(signal) = signal
            && let Some((agent_id, parent_agent_id)) =
                resolve_claude_observation_identity(self.spec().kind, event_name, payload, &hook)
        {
            let mut observation = build_claude_observation(
                payload,
                &hook,
                signal,
                agent_id,
                parent_agent_id,
                is_stop.then_some(terminal_tail.as_ref()),
            );
            enrich_root_registration(&mut observation, &hook, || {
                oauth_usage::load_account_key(login_env).ok()
            });
            decoded.attach_lifecycle(observation);
        }
        if !is_cursor
            && ask_kind.is_none()
            && decoded.lifecycle().is_some()
            && let ClaudeHook::PreToolUse {
                tool_name,
                tool_input,
            } = &hook
        {
            let cwd = decoded.routing().worktree_path().map(str::to_owned);
            decoded.set_tool_start(crate::agent_activity::ToolUse::from_parts(
                tool_name.as_deref(),
                tool_input.as_ref(),
                cwd.as_deref(),
            ));
        }
        let is_child = is_claude_child_hook(payload, &hook);
        let has_context = if is_child {
            payload_has_non_mode_context_observation(payload)
        } else {
            payload_has_context_observation(payload)
        };
        if has_context {
            decoded.set_observed_context(observe_context_with_resting(
                self.spec().kind,
                payload,
                is_stop.then_some(terminal_resting),
                true,
                !is_child,
            ));
        }
        let final_message = decoded
            .lifecycle()
            .filter(|_| !matches!(hook, ClaudeHook::StopFailure { .. }))
            .and_then(|observation| {
                final_message_for_lifecycle(payload, observation, |path| {
                    if is_stop {
                        terminal_tail.map(|tail| tail.text)
                    } else {
                        read_transcript_tail(path)
                    }
                })
            });
        decoded.set_final_message(final_message);
        Ok(decoded)
    }

    fn spawned_subagents(&self, input: SubagentSpawnInput<'_>) -> Vec<SpawnedSubagent> {
        input
            .parent_transcript_path
            .map_or_else(Vec::new, subagents::spawned_subagents_under)
    }

    fn answer_actions(&self) -> super::AnswerActions {
        ask::ANSWER_ACTIONS
    }

    fn tool_call_resolved(
        &self,
        payload: &Value,
        native_key: &str,
        _login_env: &BTreeMap<String, String>,
    ) -> bool {
        // Every hook payload carries `transcript_path`, so the proof is one
        // bounded tail read on the event that would otherwise be ignored as a
        // sibling or hold the ask through a parked end. A missing or unreadable
        // transcript proves nothing.
        transcript_tail_from_payload(payload)
            .is_some_and(|tail| statusline::tool_result_recorded(&tail, native_key))
    }
}

impl crate::agents::capabilities::InstallationCapability for ClaudeAdapter {
    fn folder_trust(
        &self,
        cwd: &Path,
        repo_root: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<crate::agents::FolderTrust> {
        Some(folder_trust::folder_trust(cwd, repo_root, login_env))
    }

    fn managed_integration(&self) -> Option<&'static dyn super::ManagedIntegration> {
        Some(&install::MANAGED_INTEGRATION)
    }
}

impl crate::agents::capabilities::SessionCapability for ClaudeAdapter {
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
        _now: Timestamp,
    ) -> Option<Vec<super::LocalSessionObservation>> {
        Some(local_sessions::discover_panes(demand, login_env))
    }

    fn local_conversation_present(
        &self,
        session_id: &crate::ids::AgentSessionId,
        cwd: &Path,
        login_env: &BTreeMap<String, String>,
    ) -> Option<bool> {
        local_sessions::conversation_present(session_id, cwd, login_env)
    }
}

impl crate::agents::capabilities::TranscriptCapability for ClaudeAdapter {
    fn parse_transcript_messages(&self, lines: &str) -> Vec<TranscriptMessage> {
        statusline::parse_messages(lines)
    }
}

impl crate::agents::capabilities::ContextCapability for ClaudeAdapter {
    fn native_compaction(
        &self,
        configured: Option<u64>,
        window: u64,
        _capacity: Option<u64>,
        _limits: Option<&crate::agents::context::ModelContextLimits>,
    ) -> Option<crate::agents::registry::NativeCompaction> {
        configured.filter(|point| *point < window).map(|point| {
            crate::agents::registry::NativeCompaction {
                point,
                capacity: window,
                raw_window: window,
                lowered: None,
            }
        })
    }

    fn prompt_cache_ttl(
        &self,
        _sign_in: Option<crate::agents::context::SignIn>,
    ) -> Option<crate::agents::context::PromptCacheLifetime> {
        Some(crate::agents::context::PromptCacheLifetime::For(
            std::time::Duration::from_secs(60 * 60),
        ))
    }

    fn context_window_for_model(&self, model: &str, prices: &PriceBook) -> Option<u64> {
        context_window_for(model, prices)
    }

    fn observe_context(&self, source: &str, payload: &Value) -> Option<super::ContextObservation> {
        observe_context_with_resting(source, payload, None, false, true)
    }

    fn observe_mod_report(&self, payload: &Value) -> Option<super::ModReport> {
        let mut report = rimz_mod::observe(payload, Timestamp::now())?;
        rimz_mod::scan_transcript(payload, &mut report, read_transcript_tail, || {
            std::thread::sleep(rimz_mod::ABORT_REREAD_PAUSE);
        });
        Some(report)
    }

    fn subagent_cost_cursor(
        &self,
        payload: &Value,
        child_id: &str,
        prior: Option<&super::SubagentUsageCursor>,
        prices: &PriceBook,
        book_fingerprint: Option<&str>,
    ) -> Option<super::SubagentUsageCursor> {
        let parent = optional_payload_string(payload, &["transcript_path"])?;
        let (prices, managed_fp) = managed_pricing::overlay_with_fingerprint(prices);
        let book_fingerprint =
            managed_pricing::combine_fingerprint(book_fingerprint, managed_fp.as_deref());
        subagent_cost::advance_cursor(
            Path::new(&parent),
            child_id,
            prior,
            &prices,
            book_fingerprint.as_deref(),
        )
    }

    fn local_context_refresh(
        &self,
        trigger: super::RefreshTrigger<'_>,
        ctx: &super::LocalContextRefreshCtx<'_>,
    ) -> Option<super::LocalContextRefresh> {
        if let super::RefreshTrigger::Hook(event_name) = trigger
            && !matches!(
                event_name,
                "SessionStart" | "UserPromptSubmit" | "PostToolUse" | "Stop"
            )
        {
            return None;
        }
        local_context::refresh(ctx)
    }
}

fn redeem_reset_credit(
    login_env: &BTreeMap<String, String>,
) -> std::result::Result<crate::agents::account::ResetCreditOffer, String> {
    oauth_usage::prepare_reset_credit(login_env).map_err(|error| error.to_string())
}

impl crate::agents::capabilities::AccountCapability for ClaudeAdapter {
    fn probe_account_profile(
        &self,
        login_env: &BTreeMap<String, String>,
        account: &crate::agents::AgentAccount,
    ) -> crate::agents::capabilities::AccountProfileProbe {
        oauth_usage::probe_profile(login_env, account)
    }

    fn reset_credit_redeemer(&self) -> Option<crate::agents::account::ResetCreditRedeemer> {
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

    fn remote_control_status(
        &self,
        account: Option<&crate::agents::AgentAccount>,
        login_env: &BTreeMap<String, String>,
    ) -> RemoteControlStatus {
        let (_, settings) = remote_control::read_rc_settings(login_env);
        let version = account
            .and_then(|account| account.version.as_deref())
            .and_then(|version| version.parse().ok());
        RemoteControlStatus {
            pane_auto: remote_control::pane_auto_enabled(&settings, version),
        }
    }
}

impl crate::agents::capabilities::SpendingCapability for ClaudeAdapter {
    fn spending_session_id<'p>(&self, path: &'p Path) -> Option<&'p str> {
        let parent = path.parent()?;
        let id = if parent.file_name().is_some_and(|name| name == "subagents") {
            parent.parent()?.file_name()?.to_str()?
        } else {
            path.file_stem()?.to_str()?
        };
        uuid::Uuid::parse_str(id).ok().map(|_| id)
    }

    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        spend::claude_config_roots(login_env)
            .into_iter()
            .flat_map(|dir| {
                crate::agents::spending::SpendingSource::tree(dir.join("projects"), "**/*.jsonl")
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
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return None;
        }
        let matches_session = |path: &Path| {
            path.components()
                .any(|component| component.as_os_str().to_string_lossy().contains(session_id))
        };
        let files: Vec<PathBuf> = self
            .transcript_files(login_env)
            .into_iter()
            .filter(|path| matches_session(path) && !subagents::is_subagent_transcript(path))
            .collect();
        files
            .iter()
            .find(|path| path.file_name().and_then(|name| name.to_str()) == Some("chat.jsonl"))
            .cloned()
            .or_else(|| files.into_iter().next())
    }

    fn session_spend_transcripts(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        let Some(main) = self.session_transcript(session_id, prior_path, login_env) else {
            return Vec::new();
        };
        let mut transcripts = vec![main.clone()];
        transcripts.extend(subagents::subagent_transcripts_under(&main));
        transcripts
    }

    fn spend_pricing_check(&self) -> Option<crate::agents::capabilities::SpendPricingCheck> {
        match managed_pricing::fingerprint_current() {
            None => Some(Box::new(|cursor: &crate::agents::spending::SpendCursor| {
                spend::cursor_pricing_fingerprint(cursor).is_none()
            })),
            Some(expected) => Some(Box::new(
                move |cursor: &crate::agents::spending::SpendCursor| {
                    spend::cursor_pricing_fingerprint(cursor).as_deref() == Some(expected.as_str())
                },
            )),
        }
    }

    /// Current Claude transcripts log no `costUSD`, so each turn is priced
    /// from its `message.usage` through the book; an older transcript's
    /// positive `costUSD` is used verbatim. The cursor carries timing and the
    /// managed-pricing fingerprint across incremental parses.
    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&crate::agents::spending::SpendCursor>,
        prices: &PriceBook,
    ) -> crate::agents::spending::SpendParse {
        let (prices, pricing_fingerprint) = managed_pricing::overlay_with_fingerprint(prices);
        spend::parse_claude_spend(path, resume, &prices, pricing_fingerprint)
    }
}

impl crate::agents::capabilities::RuntimeControlCapability for ClaudeAdapter {
    fn runtime_control_readiness(
        &self,
        enabled: bool,
        login_env: &BTreeMap<String, String>,
        project_root: Option<&Path>,
    ) -> super::runtime_control::RuntimeControlReadiness {
        remote_control::readiness(enabled, login_env, project_root)
    }

    fn prepare_runtime_control(&self, enabled: bool, login_env: &BTreeMap<String, String>) {
        remote_control::ensure_consent(enabled, login_env);
    }

    fn runtime_control_liveness(
        &self,
        project_root: &Path,
        login_env: &BTreeMap<String, String>,
    ) -> super::runtime_control::RuntimeControlLiveness {
        remote_liveness::probe(project_root, login_env)
    }

    fn runtime_control_wiring_input_path(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        Some(remote_control::settings_path(login_env))
    }
}

fn map_claude_lifecycle_signal(
    spec: &AgentSpec,
    payload: &Value,
    hook: &ClaudeHook,
    turn_error: Option<&AgentTurnError>,
    is_cursor: bool,
) -> Option<LifecycleSignal> {
    // Claude stamps the same `tool_use_id` on a call's `PreToolUse` and
    // `PostToolUse`, and a distinct one per parallel call, so it is the native
    // key that keeps an open ask alive across a sibling tool's edge. A build
    // that omits it degrades to the keyless behaviour. `PermissionRequest` has
    // no id on the wire and stays keyless on purpose: its clearing edge is the
    // approved tool's keyed `PostToolUse`, which the sibling guard admits
    // because the guard needs the *open ask* to be keyed.
    let awaiting =
        |kind, native_key, granted_mode, permission_tool| LifecycleSignal::AwaitingInput {
            extra_questions: 0,
            kind,
            ask_id: None,
            detail: None,
            native_key,
            granted_mode,
            permission_tool,
            plan_excerpt: None,
        };
    let tool_use_id = optional_payload_string(payload, &["tool_use_id"]);
    match hook {
        ClaudeHook::SessionStart(start) => Some(start.source.session_start_compaction_echo()),
        ClaudeHook::UserPromptSubmit { .. } => Some(LifecycleSignal::TurnStarted { turn_id: None }),
        ClaudeHook::SubagentStart(_) => Some(LifecycleSignal::SubagentStarted),
        // The published SubagentStop payload has no outcome or exit-code
        // field, so close the bracket without inventing an error state.
        ClaudeHook::SubagentStop { .. } => {
            Some(LifecycleSignal::SubagentStopped { errored: false })
        }
        ClaudeHook::Stop(stop) => Some(LifecycleSignal::TurnEnded {
            errored: stop_payload_errored(payload),
            parked_on_background: stop
                .background_tasks
                .as_deref()
                .is_some_and(|tasks| tasks.iter().any(BackgroundTask::is_pending))
                || stop.has_session_crons,
            turn_id: None,
        }),
        // The run fold decides whether the errored end holds the run open on a pausing class.
        ClaudeHook::StopFailure { .. } => turn_error.map(|_| LifecycleSignal::TurnEnded {
            errored: true,
            parked_on_background: false,
            turn_id: None,
        }),
        ClaudeHook::PermissionRequest {
            tool_name,
            granted_mode,
        } => spec
            .blocking_tool_kind(tool_name.as_deref())
            .is_none()
            .then(|| {
                let permission_tool = (!is_cursor)
                    .then(|| crate::agent_activity::ToolUse::from_payload(payload))
                    .flatten();
                awaiting(AskKind::Permission, None, *granted_mode, permission_tool)
            }),
        ClaudeHook::PostToolUse(tool) => Some(LifecycleSignal::ToolUsed {
            effect: spec.tool_effect(payload),
            name: tool.tool_name.clone(),
            native_key: tool_use_id,
            turn_id: None,
        }),
        ClaudeHook::PreToolUse { tool_name, .. } => {
            match spec.blocking_tool_kind(tool_name.as_deref()) {
                Some(kind) => Some(awaiting(kind, tool_use_id, None, None)),
                None => Some(LifecycleSignal::ToolUsed {
                    effect: ToolEffect::Observed,
                    name: None,
                    native_key: tool_use_id,
                    turn_id: None,
                }),
            }
        }
        ClaudeHook::PreCompact => Some(LifecycleSignal::Compacting),
        ClaudeHook::PostCompact(compact) => Some(LifecycleSignal::CompactionEnded {
            auto: compact.trigger.auto_flag(),
            failed: false,
            echo: false,
        }),
        ClaudeHook::SessionEnd { .. } => Some(LifecycleSignal::Ended),
        ClaudeHook::Other => None,
    }
}

type ObservationIdentity = (
    Option<crate::ids::AgentSessionId>,
    Option<crate::ids::AgentSessionId>,
);

fn is_claude_child_hook(payload: &Value, hook: &ClaudeHook) -> bool {
    if hook.subagent_common().is_some() {
        return true;
    }
    let payload_agent_id = optional_payload_string(payload, &["agent_id"]);
    let payload_session_id = optional_payload_string(payload, &["session_id"]);
    payload_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .zip(
            payload_session_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
        )
        .is_some_and(|(child, parent)| child != parent)
}

fn resolve_claude_observation_identity(
    kind: &str,
    event_name: &str,
    payload: &Value,
    hook: &ClaudeHook,
) -> Option<ObservationIdentity> {
    let typed_common = hook.subagent_common();
    let payload_agent_id = optional_payload_string(payload, &["agent_id"]);
    let payload_session_id = optional_payload_string(payload, &["session_id"]);
    let child_id = typed_common
        .and_then(|common| common.agent_id.as_deref())
        .or(payload_agent_id.as_deref());
    let parent_id = typed_common
        .and_then(|common| common.common.session_id.as_deref())
        .or(payload_session_id.as_deref());
    let distinct_child = child_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .zip(parent_id.map(str::trim).filter(|value| !value.is_empty()))
        .is_some_and(|(child, parent)| child != parent);

    if typed_common.is_some() || distinct_child {
        match resolve_subagent_identity(kind, event_name, child_id, parent_id, payload) {
            SubagentIdentity::Resolved {
                agent_id,
                parent_agent_id,
            } => Some((Some(agent_id), Some(parent_agent_id))),
            SubagentIdentity::Quarantined => None,
        }
    } else {
        match resolve_root_identity(kind, event_name, child_id, parent_id) {
            RootIdentity::Root { agent_id } => Some((agent_id, None)),
            RootIdentity::ForeignChild => None,
        }
    }
}

fn enrich_root_registration(
    observation: &mut AgentLifecycleObservation,
    hook: &ClaudeHook,
    load_account_key: impl FnOnce() -> Option<String>,
) {
    if observation.parent_agent_id.is_some()
        || !matches!(observation.signal, LifecycleSignal::Registered)
    {
        return;
    }
    observation.account_key = load_account_key();
    let ClaudeHook::SessionStart(start) = hook else {
        return;
    };
    observation.origin = match start.source {
        SessionSource::Startup | SessionSource::Clear => Some(SessionOrigin::Fresh),
        SessionSource::Fork => Some(SessionOrigin::Forked),
        SessionSource::Resume
        | SessionSource::Compact
        | SessionSource::New
        | SessionSource::Unknown => None,
    };
}

fn build_claude_observation(
    payload: &Value,
    hook: &ClaudeHook,
    signal: LifecycleSignal,
    agent_id: Option<crate::ids::AgentSessionId>,
    parent_agent_id: Option<crate::ids::AgentSessionId>,
    prefetched_tail: Option<Option<&crate::agents::transcript_fs::TranscriptTail>>,
) -> AgentLifecycleObservation {
    let transcript_path = optional_payload_string(payload, &["session_id"])
        .and_then(|_| optional_payload_string(payload, &["transcript_path"]));
    // A subagent payload carries both transcripts: `transcript_path` is the
    // parent's and `agent_transcript_path` is the child's. Reading the parent's
    // for a child would stamp the parent's newest model and token total onto the
    // child's row, so a child sources usage from its own transcript alone —
    // absent that, usage stays unknown rather than borrowed.
    let usage = match hook {
        ClaudeHook::SubagentStop {
            agent_transcript_path,
            ..
        } => agent_transcript_path
            .as_deref()
            .map(|path| {
                usage_from_transcript(
                    Path::new(path),
                    TranscriptUsageScope::SubagentFile(agent_id.as_deref()),
                )
            })
            .unwrap_or_default(),
        _ if parent_agent_id.is_some() => TranscriptUsage::default(),
        _ => match (transcript_path.as_deref(), prefetched_tail) {
            (Some(path), Some(Some(tail))) => {
                usage_from_tail_or_retry(Path::new(path), tail, TranscriptUsageScope::Root)
            }
            (Some(path), None) => {
                usage_from_transcript(Path::new(path), TranscriptUsageScope::Root)
            }
            _ => TranscriptUsage::default(),
        },
    };
    let payload_model = match hook {
        ClaudeHook::SessionStart(start) => start.common.model.clone(),
        _ => None,
    }
    .or_else(|| optional_payload_string(payload, &["model"]));
    let model = payload_model.clone().or(usage.model);
    // Assert a window only when the `[1m]` marker is actually present; a
    // marker-less hook leaves it `None` so the established window carries
    // forward. The gauge percentage is derived downstream from the folded
    // window, never baked here against a guessed denominator.
    let context_window = extended_context_window(model.as_deref());
    let mut observation =
        AgentLifecycleObservation::new(agent_id, signal).with_worktree_from_payload(payload);
    // Shells belong to the root session: a subagent's hooks target its child
    // row, and the parent's `Stop` lists every shell the session runs.
    if parent_agent_id.is_none() {
        if let ClaudeHook::SessionEnd { reason } = hook {
            observation.end_reason = *reason;
        }
        let now = Timestamp::now();
        observation.background_shells = claude_background_shells(hook, now);
        observation.background_scripts = claude_background_scripts(payload, hook, now);
        // A call a script makes carries a `repl_` key, and nothing in the payload
        // names the script, so an ask it opens holds every listed script.
        observation.script_ask = matches!(
            &observation.signal,
            LifecycleSignal::AwaitingInput { native_key: Some(key), .. } if key.starts_with("repl_")
        );
    }
    observation.parent_agent_id = parent_agent_id;
    observation.task = claude_task(payload, hook.subagent_common());
    observation.prompt = SanitizedPrompt::new(match hook {
        ClaudeHook::UserPromptSubmit { prompt } => prompt.as_deref(),
        _ => None,
    });
    observation.transcript_path = transcript_path;
    observation.launch.model = model;
    observation.launch.effort = claude_effort(payload, hook);
    let explicit_total = (observation.parent_agent_id.is_none())
        .then(|| payload_total_tokens(payload, None))
        .flatten();
    observation.usage = if let Some(explicit) = explicit_total {
        super::AgentUsageSummary::from_reading(ContextReading::occupancy_only(
            Occupancy::tokens(explicit),
            OccupancyMeasure::ProviderFigure,
            Timestamp::UNIX_EPOCH,
        ))
    } else if observation.parent_agent_id.is_some() {
        match usage.source {
            TranscriptUsageSource::Usage => CallSplit::new(
                usage.fresh_input_tokens,
                usage.cache_write_input_tokens,
                usage.cache_read_input_tokens,
                usage.output_tokens,
            )
            .map(|call| {
                super::AgentUsageSummary::from_reading(ContextReading::from_call(
                    call,
                    Timestamp::UNIX_EPOCH,
                ))
            })
            .unwrap_or_default(),
            TranscriptUsageSource::Boundary
            | TranscriptUsageSource::Fresh
            | TranscriptUsageSource::Unknown => super::AgentUsageSummary::default(),
        }
    } else {
        match usage.source {
            TranscriptUsageSource::Usage => CallSplit::new(
                usage.fresh_input_tokens,
                usage.cache_write_input_tokens,
                usage.cache_read_input_tokens,
                usage.output_tokens,
            )
            .map(|call| {
                super::AgentUsageSummary::from_reading(ContextReading::from_call(
                    call,
                    Timestamp::UNIX_EPOCH,
                ))
            })
            .unwrap_or_default(),
            TranscriptUsageSource::Boundary => match usage.total_tokens {
                Some(post) => {
                    super::AgentUsageSummary::from_reading(ContextReading::occupancy_only(
                        Occupancy::tokens(post),
                        OccupancyMeasure::ProviderFigure,
                        Timestamp::UNIX_EPOCH,
                    ))
                }
                None => super::AgentUsageSummary::cleared(),
            },
            TranscriptUsageSource::Fresh => {
                super::AgentUsageSummary::from_reading(ContextReading::occupancy_only(
                    Occupancy::tokens(0),
                    OccupancyMeasure::ProviderFigure,
                    Timestamp::UNIX_EPOCH,
                ))
            }
            TranscriptUsageSource::Unknown => super::AgentUsageSummary::default(),
        }
    }
    .with_context_window(context_window);
    observation
}

fn final_message_for_lifecycle(
    payload: &Value,
    observation: &AgentLifecycleObservation,
    read_tail: impl FnOnce(&Path) -> Option<String>,
) -> Option<String> {
    let needs_terminal_message = observation.signal.terminal_disposition().is_some();
    let needs_conversation_message = observation.parent_agent_id.is_none()
        && matches!(
            observation.signal,
            LifecycleSignal::TurnEnded { .. } | LifecycleSignal::AwaitingInput { .. }
        );
    if !needs_terminal_message && !needs_conversation_message {
        return None;
    }

    optional_payload_string(payload, &["last_assistant_message", "assistant_message"])
        .as_deref()
        .and_then(non_empty_trimmed)
        .or_else(|| {
            let path = observation
                .transcript_path
                .as_deref()
                .or_else(|| payload.get("transcript_path").and_then(Value::as_str))?;
            let tail = read_tail(Path::new(path))?;
            statusline::last_assistant_message(&tail)
        })
}

fn observe_context_with_resting(
    source: &str,
    payload: &Value,
    prefetched_resting: Option<Option<Option<statusline::RestingTurnOutcome>>>,
    require_fields: bool,
    include_permission_mode: bool,
) -> Option<super::ContextObservation> {
    let (agent_id, mut context) = statusline::parse_context(payload, source, Timestamp::now())?;
    let permission_mode_observed = include_permission_mode
        && payload
            .get("permission_mode")
            .and_then(Value::as_str)
            .is_some_and(|raw| !raw.trim().is_empty());
    let live_mode = context
        .permission_mode
        .take()
        .filter(|_| include_permission_mode);
    let has_non_mode_fields =
        context != crate::agents::AgentContext::new(source, context.observed_at);
    context.permission_mode = live_mode;
    if require_fields && !permission_mode_observed && !has_non_mode_fields {
        return None;
    }
    let (turn_error_observed, resting) = match prefetched_resting {
        Some(Some(resting)) => (true, resting),
        Some(None) => (false, None),
        None if require_fields && !has_non_mode_fields => (false, None),
        None => match transcript_tail_from_payload(payload) {
            Some(tail) => (true, statusline::detect_resting_turn(&tail)),
            None => (false, None),
        },
    };
    match resting {
        Some(statusline::RestingTurnOutcome::Died(error)) => context.turn_error = Some(error),
        Some(statusline::RestingTurnOutcome::Interrupted(at)) => {
            context.settle = Some(TurnSettle::new(at, TurnSettleOutcome::Interrupted));
        }
        None => {}
    }
    let mut observation = super::ContextObservation::new(agent_id, context)?;
    observation.turn_error_observed = turn_error_observed;
    observation.permission_mode_observed = permission_mode_observed;
    Some(observation)
}

fn transcript_tail_from_payload(payload: &Value) -> Option<String> {
    let path = optional_payload_string(payload, &["transcript_path"])?;
    read_transcript_tail(Path::new(&path))
}

fn claude_task(payload: &Value, subagent_common: Option<&ClaudeCommon>) -> Option<String> {
    match subagent_common {
        Some(c) => c.agent_type.clone().or_else(|| {
            optional_payload_string(payload, &["subagent_type", "description", "task"])
        }),
        None => {
            sanitize_user_prompt(optional_payload_string(payload, &["task", "prompt"]).as_deref())
        }
    }
}

fn claude_effort(payload: &Value, hook: &ClaudeHook) -> Option<String> {
    match hook {
        ClaudeHook::Stop(stop) => stop.common.effort.as_ref(),
        ClaudeHook::SubagentStop { common, .. } => common.effort.as_ref(),
        _ => None,
    }
    .and_then(|e| e.level.clone())
    .or_else(|| optional_payload_string(payload, &["thinking_level"]))
}

/// What a root hook proves about the session's background shells: a Bash
/// launch that returned a `backgroundTaskId` (explicit `run_in_background` or
/// an auto-backgrounded timeout), a `Stop` task list, or a task-notification
/// prompt for tasks that stopped running.
fn claude_background_shells(hook: &ClaudeHook, now: Timestamp) -> Option<BackgroundShellReport> {
    match hook {
        ClaudeHook::PostToolUse(post) => {
            if post.tool_name.as_deref() != Some("Bash") {
                return None;
            }
            let id = post
                .tool_response
                .as_ref()?
                .get("backgroundTaskId")?
                .as_str()
                .filter(|id| !id.is_empty())?;
            let input_text = |key: &str| {
                post.tool_input
                    .as_ref()
                    .and_then(|input| input.get(key))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            };
            Some(BackgroundShellReport::Started {
                shell: BackgroundShell {
                    id: id.to_owned(),
                    command: input_text("command"),
                    description: input_text("description"),
                    started_at: now,
                },
            })
        }
        ClaudeHook::Stop(stop) => {
            let shells = stop
                .background_tasks
                .as_deref()?
                .iter()
                .filter(|task| task.is_pending() && !is_script_task(task))
                .filter_map(|task| task.as_shell(now))
                .collect();
            Some(BackgroundShellReport::Snapshot { shells })
        }
        ClaudeHook::UserPromptSubmit { prompt } => {
            let ids = finished_task_notification_ids(prompt.as_deref()?);
            (!ids.is_empty()).then_some(BackgroundShellReport::Finished { ids })
        }
        _ => None,
    }
}

/// What a root hook proves about the session's code-mode scripts, keyed by the
/// `REPL` call's `tool_use_id`: its `PreToolUse` starts one, and its
/// `PostToolUse`, which Claude sends when the script settles (after the turn's
/// `Stop` when the script outlived it), finishes it. A `Stop` task list with no
/// pending script task (`code`, or `shell` without a `command`) proves none runs;
/// one that still lists a script leaves the list alone, since its task id
/// matches no `tool_use_id`. The commands a script runs fire their own `Bash`
/// hooks, which report nothing here.
const SCRIPT_TOOL: &str = "REPL";

fn is_script_task(task: &BackgroundTask) -> bool {
    match task.kind.as_deref() {
        Some("code") => true,
        Some("shell") => task.command.is_none(),
        _ => false,
    }
}

fn claude_background_scripts(
    payload: &Value,
    hook: &ClaudeHook,
    now: Timestamp,
) -> Option<BackgroundScriptReport> {
    let tool_use_id =
        || optional_payload_string(payload, &["tool_use_id"]).filter(|id| !id.is_empty());
    match hook {
        ClaudeHook::PreToolUse {
            tool_name,
            tool_input,
        } if tool_name.as_deref() == Some(SCRIPT_TOOL) => Some(BackgroundScriptReport::Started {
            script: BackgroundScript {
                id: tool_use_id()?,
                description: tool_input
                    .as_ref()
                    .and_then(|input| input.get("description"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                started_at: now,
                held_by: None,
            },
        }),
        ClaudeHook::PostToolUse(post) if post.tool_name.as_deref() == Some(SCRIPT_TOOL) => {
            Some(BackgroundScriptReport::Finished { id: tool_use_id()? })
        }
        ClaudeHook::Stop(stop) => {
            let script_runs = stop
                .background_tasks
                .as_deref()?
                .iter()
                .any(|task| task.is_pending() && is_script_task(task));
            (!script_runs).then_some(BackgroundScriptReport::NoneRunning)
        }
        _ => None,
    }
}

/// Context-window usage derived from a Claude transcript tail. Carries the
/// latest turn's token total (context-occupying input plus output), the gauge
/// numerator the fold scales against the resolved window, plus the four
/// components that total is summed from. Claude reports the split on every
/// assistant record, so keeping it costs nothing and lets the card show where
/// the window actually went (fresh input vs. cache reuse vs. output).
#[derive(Default)]
struct TranscriptUsage {
    source: TranscriptUsageSource,
    total_tokens: Option<u64>,
    fresh_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_write_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    model: Option<String>,
    /// Whether the newest request ran in fast mode, from its `usage.speed`;
    /// `None` when that request names no speed.
    fast: Option<bool>,
}

#[derive(Default)]
enum TranscriptUsageSource {
    #[default]
    Unknown,
    Fresh,
    Usage,
    Boundary,
}

/// The 1M-token context window when the model id carries the `[1m]` beta marker
/// (`claude-opus-4-8[1m]`), else `None` — a bare id is *unknown*, not 200k. The
/// marker rides only the hook payload's `model` field (the transcript always
/// writes the bare id), so a marker-less hook cannot distinguish a true 200k
/// model from a 1M model whose payload dropped the marker. Returning `None`
/// lets the caller resolve the exact price-book row when available. The
/// statusline window outranks the lifecycle window; the 200k spec default is
/// the final fallback when neither reports a window.
fn extended_context_window(model: Option<&str>) -> Option<u64> {
    const EXTENDED: u64 = 1_000_000;
    model
        .filter(|model| model.contains("[1m]"))
        .map(|_| EXTENDED)
}

fn context_window_for(model: &str, prices: &PriceBook) -> Option<u64> {
    extended_context_window(Some(model)).or_else(|| {
        prices
            .exact_price(model)
            .and_then(|price| price.max_input_tokens)
    })
}

/// The wider retry's budget: every observed boundary-to-usage gap fits within 1 MiB.
const COMPACTION_TAIL_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy)]
enum TranscriptUsageScope<'a> {
    Root,
    SubagentExact(&'a str),
    SubagentFile(Option<&'a str>),
}

/// Derive context-window usage from the tail of a Claude transcript JSONL.
/// Reads a bounded tail and takes the most recent assistant `message.usage`,
/// or the newer `compact_boundary` record's post-compaction size, retrying once
/// at 1 MiB if neither is in the default tail.
fn usage_from_transcript(path: &Path, scope: TranscriptUsageScope<'_>) -> TranscriptUsage {
    read_transcript_tail_with_status(path)
        .map(|tail| usage_from_tail_or_retry(path, &tail, scope))
        .unwrap_or_default()
}

fn usage_from_tail_or_retry(
    path: &Path,
    tail: &crate::agents::transcript_fs::TranscriptTail,
    scope: TranscriptUsageScope<'_>,
) -> TranscriptUsage {
    let usage = usage_from_tail(&tail.text, scope, tail.whole_file);
    if tail.whole_file || !matches!(usage.source, TranscriptUsageSource::Unknown) {
        return usage;
    }
    read_transcript_tail_with_budget(path, COMPACTION_TAIL_BYTES)
        .map(|tail| usage_from_tail(&tail.text, scope, tail.whole_file))
        .unwrap_or_default()
}

#[cfg(test)]
fn usage_from_transcript_tail(
    text: &str,
    agent_id: Option<&str>,
    whole_file: bool,
) -> TranscriptUsage {
    let scope = agent_id.map_or(
        TranscriptUsageScope::Root,
        TranscriptUsageScope::SubagentExact,
    );
    usage_from_tail(text, scope, whole_file)
}

fn usage_from_tail(
    text: &str,
    scope: TranscriptUsageScope<'_>,
    whole_file: bool,
) -> TranscriptUsage {
    // Newest-first: the last assistant usage record wins. A truncated leading
    // line from the tail seek simply fails to parse and is skipped.
    for line in text.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let record_agent_id = value
            .get("agentId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        let in_scope = match scope {
            TranscriptUsageScope::Root => {
                value.get("isSidechain").and_then(Value::as_bool) != Some(true)
                    && record_agent_id.is_none()
            }
            TranscriptUsageScope::SubagentExact(agent_id) => record_agent_id == Some(agent_id),
            TranscriptUsageScope::SubagentFile(agent_id) => {
                record_agent_id.is_none() || record_agent_id == agent_id
            }
        };
        if !in_scope {
            continue;
        }
        // Every usage record older than a compaction boundary was measured
        // before the compaction, so the boundary ends the walk with the size
        // it records for the compacted window, or with no reading.
        if value.get("subtype").and_then(Value::as_str) == Some("compact_boundary") {
            return TranscriptUsage {
                source: TranscriptUsageSource::Boundary,
                total_tokens: value
                    .pointer("/compactMetadata/postTokens")
                    .and_then(Value::as_u64),
                ..TranscriptUsage::default()
            };
        }
        let message = value.get("message");
        let Some(usage) = message.and_then(|m| m.get("usage")) else {
            continue;
        };
        let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        let fresh_input = field("input_tokens");
        let cache_read = field("cache_read_input_tokens");
        let cache_write = field("cache_creation_input_tokens");
        let context_tokens = fresh_input
            .saturating_add(cache_read)
            .saturating_add(cache_write);
        let output = field("output_tokens");
        if context_tokens == 0 {
            continue;
        }
        let model = message
            .and_then(|m| m.get("model"))
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
            .map(ToOwned::to_owned);
        // Raw tokens only: the window divisor is resolved downstream from the
        // folded window, which carries the `[1m]`-marked model's bump.
        return TranscriptUsage {
            source: TranscriptUsageSource::Usage,
            total_tokens: Some(context_tokens.saturating_add(output)),
            fresh_input_tokens: Some(fresh_input),
            cache_read_input_tokens: Some(cache_read),
            cache_write_input_tokens: Some(cache_write),
            output_tokens: Some(output),
            model,
            fast: usage
                .get("speed")
                .and_then(Value::as_str)
                .map(|speed| speed == "fast"),
        };
    }
    if whole_file {
        TranscriptUsage {
            source: TranscriptUsageSource::Fresh,
            total_tokens: Some(0),
            ..TranscriptUsage::default()
        }
    } else {
        TranscriptUsage::default()
    }
}

#[cfg(test)]
mod tests;
