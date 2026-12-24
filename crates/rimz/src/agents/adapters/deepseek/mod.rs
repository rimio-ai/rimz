//! DeepSeek (`dsh-tui`) built-in adapter: in-process Cordis plugin hooks and
//! installer, pane recognition, composer messaging keys, platform account grant
//! and wallet balance probes, and session-log-derived discovery, fallback
//! lifecycle, resume, history, context fill, and spend.

mod account;
mod context;
mod install;
mod log;
mod payloads;
mod session;
mod spend;
mod transcript;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

use crate::agents::capabilities::*;
use crate::agents::context::reading::{ChannelReadingShape, ContextReadingShape};
use crate::agents::definition::*;
use crate::agents::hook_types::{HookEventSpec, decode_catalog_hook};
use crate::agents::lifecycle::{LifecycleSignal, ToolEffect};
use crate::agents::managed_source::ManagedIntegration;
use crate::agents::payload::decode_or_default;
use crate::agents::question;
use crate::agents::{
    ActionRecipes, AgentContext, AgentLifecycleObservation, AgentTurnError, AskKind,
    CompactContinuation, CompactGuidance, CompactMidTurn, CompactRecipe, ContextObservation,
    DeliverRecipes, FieldPatch, HookOutput, HookRouting, LocalContextPatch, LocalContextRefresh,
    LocalContextRefreshCtx, LocalSessionObservation, RefreshTrigger, Result, SanitizedPrompt,
    SessionOrigin, SubagentIdentity, TranscriptMessage, TranscriptPage, TranscriptPosition,
    TranscriptStat, TurnErrorClass, non_empty_trimmed, optional_payload_string, pricing,
    resolve_subagent_identity,
};
use crate::ids::AgentSessionId;
use crate::pane::keys::{KeyStep, NamedKey};

static DEEPSEEK_SPEC: AgentSpec = AgentSpec {
    kind: "deepseek",
    aliases: &[],
    display_name: "DeepSeek",
    bin_names: &["dsh-tui", "dst"],
    bin_identity: None,
    process_names: &["dsh-tui"],
    extra_bin_dirs: &[],
    brand: Brand {
        emblem: None,
        color: 69,
        color_rgb: (0x4b, 0x6f, 0xff),
    },
    plan_label: PlanLabel::Prefixed { prefix: "DeepSeek" },
    plan_capacities: None,
    expected_windows: &[],
    tools: ToolClassification {
        input_key: None,
        mutating: &[
            "write",
            "edit",
            "apply_patch",
            "str_replace_editor",
            "bash",
            "pwsh",
            "terminal_send",
        ],
        editing: &["write", "edit", "apply_patch", "str_replace_editor"],
        blocking: &[],
    },
    tool_rules: crate::agents::skills::ToolRules::Unsupported,
    host_skills: crate::agents::skills::HostSkills::Unsupported,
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
        local_session_discovery: LocalSessionDiscovery::FullScan,
        daemon_hooked_sessions: false,
        transcript_origin_override: false,
        direct_account_usage: true,
        same_pane_session: crate::agents::SamePaneSessionPolicy::KeepPrimary,
        remote_control: RemoteControlCapability {
            pane_sessions: false,
            background_sessions: false,
        },
        request_start_record: RequestStartRecord::Unrecorded,
        allows_scenario_set_model: true,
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
    default_context_window: None,
    default_model: None,
    thread_key: ThreadKey::PerFile,
    launch: LaunchSpec {
        program: Some("dsh-tui"),
        prompt: PromptStyle::PositionalAfterDoubleDash,
        resume: Some(SessionCommand {
            before_id: &["dsh-tui", "--resume"],
            after_id: &[],
        }),
        definitions: DefinitionSpec {
            home_series: Some("DeepSeek"),
            ..DefinitionSpec::EMPTY
        },
        // `DSH_PERMISSION_MODE` is read on fresh launches; dsh ignores it when resuming a session
        // that already recorded permission planes. `auto` is reserved and refused by dsh, so Auto
        // downgrades to Ask (`workspace-write`), while AutoApprove uses Yolo (`danger-full-access`)
        // and records AutoApprove. No default keeps `~/.dsh-tui/permission.json`.
        permission: LaunchPermissionArgs {
            env: Some(PermissionEnv {
                key: "DSH_PERMISSION_MODE",
                ask: Some("workspace-write"),
                auto: None,
                yolo: Some("danger-full-access"),
                plan: Some("read-only"),
            }),
            default: None,
            mapped_modes: [
                PermissionMode::Plan,
                PermissionMode::Ask,
                PermissionMode::Ask,
                PermissionMode::Yolo,
            ],
            auto_approve: super::AutoApproveSupport::RunsAsYolo,
            ..LaunchPermissionArgs::EMPTY
        },
        // Built-in `dsh-compaction-basic` ships with `auto: true`, `thresholdRatio: 0.8`,
        // `headroomTokens: 65536` and no launch ceiling flag, so RimZ must not double-enforce.
        native_auto_compact: true,
        presets: PresetMatchers {
            model_unsupported_reason: Some(
                "dsh-tui reads ~/.dsh-tui/model.json globally with no per-launch override",
            ),
            effort_unsupported_reason: Some(
                "dsh-tui reads ~/.dsh-tui/effort.json globally with no per-launch override",
            ),
            ..PresetMatchers::EMPTY
        },
        ..LaunchSpec::EMPTY
    },
    actions: ActionRecipes {
        deliver: Some(DeliverRecipes {
            send_now: Some(&[KeyStep::now(NamedKey::Enter)]),
            // On Chat, Tab runs queueSend only while working (no-op when resting); Space
            // then Backspace leaves the draft unchanged (even after a paste fold block),
            // and Enter submits when resting or is a no-op on the cleared draft after Tab
            // queues. On Launchpad, Tab moves focus off the input onto the first param
            // chip, Space appends a space and returns focus to the input box, Backspace
            // removes the space, and Enter submits instead of opening the model picker.
            queue: Some(&[
                KeyStep::now(NamedKey::Tab),
                KeyStep::after_ms(100, NamedKey::Space),
                KeyStep::after_ms(100, NamedKey::Backspace),
                KeyStep::after_ms(100, NamedKey::Enter),
            ]),
            slash_command: Some(&[KeyStep::now(NamedKey::Enter)]),
            interrupt: Some(&[KeyStep::now(NamedKey::Escape)]),
        }),
        // dsh-tui intercepts `/compact` locally ignoring trailing text, and refuses it with a
        // warning toast while `state.working` is true (`channel/compaction.js`).
        compact: Some(CompactRecipe {
            token: "/compact",
            guidance: CompactGuidance::Bare,
            continuation: CompactContinuation::SeparatePrompt,
            mid_turn: CompactMidTurn::InterruptThenCommand,
        }),
    },
};

const DEEPSEEK_HOOKS: &[HookEventSpec] = &[
    HookEventSpec::lifecycle(
        "session_start",
        r#"{"session_id":"sess-1","cwd":"/work/repo","source":"create","agent_version":"0.2.2-rc.5"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "turn_start",
        r#"{"session_id":"sess-1","cwd":"/work/repo","turn":1,"prompt":"fix auth"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "tool_start",
        r#"{"session_id":"sess-1","tool_name":"edit","call_id":"call-1"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "tool_end",
        r#"{"session_id":"sess-1","tool_name":"edit","call_id":"call-1","is_error":false}"#,
    )
    .progress(),
    HookEventSpec::blocking(
        "approval_request",
        r#"{"session_id":"sess-1","tool_name":"bash","call_id":"call-2","reason":"run git push"}"#,
        AskKind::Permission,
    ),
    HookEventSpec::lifecycle(
        "approval_resolved",
        r#"{"session_id":"sess-1","tool_name":"bash","call_id":"call-2"}"#,
    )
    .progress(),
    HookEventSpec::blocking(
        "user_questions_request",
        r#"{"session_id":"sess-1","ask_kind":"question","request_id":"q-1","questions":[{"question":"Proceed?"}]}"#,
        AskKind::Question,
    ),
    HookEventSpec::lifecycle(
        "user_questions_resolved",
        r#"{"session_id":"sess-1","ask_kind":"question","request_id":"q-1"}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "compaction_start",
        r#"{"session_id":"sess-1","compaction_id":"cmp-1","auto":true}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "compaction_end",
        r#"{"session_id":"sess-1","compaction_id":"cmp-1","auto":true,"failed":false}"#,
    )
    .progress(),
    HookEventSpec::lifecycle(
        "subagent_start",
        r#"{"session_id":"sess-1","parent_session_id":"sess-1","child_id":"child-1","cwd":"/work/repo"}"#,
    ),
    HookEventSpec::lifecycle(
        "subagent_end",
        r#"{"session_id":"sess-1","parent_session_id":"sess-1","child_id":"child-1","stop_reason":"completed"}"#,
    ),
    HookEventSpec::lifecycle(
        "turn_end",
        r#"{"session_id":"sess-1","turn":1,"reason":{"kind":"completed"}}"#,
    )
    .progress(),
    HookEventSpec::lifecycle("session_end", r#"{"session_id":"sess-1"}"#).session_ended(),
];

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct DeepSeekAdapter;

impl CoreCapability for DeepSeekAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &DEEPSEEK_SPEC
    }

    #[cfg(test)]
    fn conformance(&self) -> crate::agents::AdapterConformance {
        let mut classification =
            crate::agents::hook_types::catalog_classification_corpus(DEEPSEEK_HOOKS);
        classification.push(crate::agents::ClassificationSample::new(
            "user_questions_request",
            serde_json::json!({
                "session_id": "sess-1",
                "ask_kind": "plan_approval",
                "request_id": "plan-1",
                "detail": "Approve plan"
            }),
            crate::agents::AgentHookClass::AwaitingUser,
            Some(AskKind::PlanApproval),
        ));
        classification.push(crate::agents::ClassificationSample::new(
            "user_questions_request",
            serde_json::json!({
                "session_id": "sess-1",
                "ask_kind": "permission",
                "request_id": "perm-1",
                "detail": "Allow write"
            }),
            crate::agents::AgentHookClass::AwaitingUser,
            Some(AskKind::Permission),
        ));
        crate::agents::AdapterConformance {
            classification,
            spend: Some(spend::spend_fixture()),
            local_session: Some(session::fixture_observation()),
            context_model: vec![context::context_model_fixture()],
            ..crate::agents::AdapterConformance::default()
        }
    }
}

impl LaunchCapability for DeepSeekAdapter {
    fn config_home_env_keys(&self) -> &'static [&'static str] {
        &["DSH_HOME"]
    }

    fn config_home(&self, env: &BTreeMap<String, String>) -> Option<PathBuf> {
        match classify_dsh_home(env) {
            DshHome::Valid(path) => Some(path),
            DshHome::Invalid { fallback, .. } => fallback,
            DshHome::UnsetNoHome => None,
        }
    }

    fn invalid_config_home(&self, env: &BTreeMap<String, String>) -> Option<(String, String)> {
        match classify_dsh_home(env) {
            DshHome::Invalid { message, .. } => Some((message, DSH_HOME_FIX.to_owned())),
            DshHome::Valid(_) | DshHome::UnsetNoHome => None,
        }
    }

    fn skills_home(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    fn project_skills(&self) -> ProjectSkills {
        ProjectSkills::Native
    }

    fn launch_env(&self) -> Vec<(&'static str, &'static str)> {
        // Skip Launchpad (whose single-line paste flattens newlines needed for
        // delivery alignment) and set the workspace target so fresh homes without
        // ~/.dsh-tui/home.json skip the one-shot workspace home screen.
        vec![
            ("DSH_TUI_NO_LAUNCHPAD", "1"),
            ("DSH_TUI_WORKSPACE_TARGET", "."),
        ]
    }

    fn rejected_extra_arg(&self, extra_args: &[String]) -> Option<RejectedLaunchArg> {
        let args: Vec<&str> = extra_args.iter().map(String::as_str).collect();
        (classify_tui_args(&args) == ParsedTuiArgs::ForeignBackend).then_some(RejectedLaunchArg {
            flag: "--backend",
            reason: "DeepSeek runs on the native dsh backend only; remove --backend or pass --backend dsh",
        })
    }

    fn is_interactive_process(&self, command: &str) -> bool {
        // RimZ's `rimz agents exec deepseek` wrapper launches the interactive TUI
        // only, and carries provider extra args inside `--request-file` (checked by
        // `rejected_extra_arg` before launch) rather than on the wrapper argv.
        if crate::proc::command::effective_program_info(command).from_exec_wrapper {
            return true;
        }
        let argv = crate::proc::command::effective_argv(command);
        let args = argv.words.get(1..).unwrap_or(&[]);
        matches!(classify_tui_args(args), ParsedTuiArgs::Interactive { .. })
    }
}

enum DshHome {
    Valid(PathBuf),
    Invalid {
        message: String,
        fallback: Option<PathBuf>,
    },
    UnsetNoHome,
}

const DSH_HOME_FIX: &str = "set DSH_HOME to an absolute directory that is neither `/` nor `$HOME` or an ancestor of `$HOME`, or unset `DSH_HOME`";

fn classify_dsh_home(env: &BTreeMap<String, String>) -> DshHome {
    let home = env
        .get("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| crate::utils::path::normalize_path_lexical(Path::new(home)));
    if let Some(raw) = env.get("DSH_HOME").filter(|value| !value.is_empty()) {
        let invalid = |reason| DshHome::Invalid {
            message: format!("invalid DSH_HOME `{raw}`: {reason}"),
            fallback: home.as_ref().map(|home| home.join(".dsh")),
        };
        let path = Path::new(raw);
        if !path.is_absolute() {
            return invalid("must be an absolute path");
        }
        let normalized = crate::utils::path::normalize_path_lexical(path);
        if normalized.parent().is_none() {
            return invalid("cannot be the filesystem root `/`");
        }
        if home
            .as_ref()
            .is_some_and(|home| home.starts_with(&normalized))
        {
            return invalid("cannot equal or contain `$HOME`");
        }
        return DshHome::Valid(normalized);
    }
    match home {
        Some(home) => DshHome::Valid(home.join(".dsh")),
        None => DshHome::UnsetNoHome,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedTuiArgs {
    Interactive { resume_id: Option<AgentSessionId> },
    NonInteractive,
    ForeignBackend,
}

/// Classify `dsh-tui` / `dst` arguments following `bin/dsh-tui.js`, distinguishing
/// a non-`dsh` or malformed `--backend` from other non-interactive subcommands.
fn classify_tui_args(args: &[&str]) -> ParsedTuiArgs {
    // Stage 1: exact first-argument subcommand/help/version dispatch in `dsh-tui.js`.
    if let Some(&first) = args.first()
        && matches!(
            first,
            "version"
                | "--version"
                | "-v"
                | "help"
                | "--help"
                | "-h"
                | "cli"
                | "run"
                | "-p"
                | "--print"
                | "session"
                | "models"
                | "skills"
                | "mcp"
                | "auth"
                | "capabilities"
                | "dsh"
                | "doctor"
                | "safe"
                | "update"
                | "migrate"
        )
    {
        return ParsedTuiArgs::NonInteractive;
    }

    // Stage 2+3: scan leading host prefix, `--backend`, and resume flags up to `--`,
    // matching `bin/dsh-tui.js:1656-1758` ("each flag sets it, the last one wins").
    let mut seen_app_arg = false;
    let mut backend: Option<&str> = None;
    let mut last_resume: Option<Option<&str>> = None;
    let mut idx = 0;

    while idx < args.len() {
        let arg = args[idx];
        if arg == "--" {
            break;
        }
        if !seen_app_arg {
            let flag = arg.split('=').next().unwrap_or(arg);
            if matches!(flag, "--profile" | "--from-default-profile" | "--patch") {
                idx += if arg == flag { 2 } else { 1 };
                continue;
            }
            if matches!(
                arg,
                "--dump-config"
                    | "--dump-default-config"
                    | "--dump-config-schema"
                    | "-V"
                    | "--version"
            ) {
                return ParsedTuiArgs::NonInteractive;
            }
        }
        if arg == "--backend" || arg.starts_with("--backend=") {
            let value = if let Some(rest) = arg.strip_prefix("--backend=") {
                rest.trim()
            } else {
                idx += 1;
                args.get(idx).copied().unwrap_or("").trim()
            };
            if value.is_empty() || value == "--" {
                return ParsedTuiArgs::ForeignBackend;
            }
            backend = Some(value);
            idx += 1;
            continue;
        }
        if arg == "--resume" || arg == "-c" || arg == "--continue" || arg.starts_with("--resume=") {
            let explicit = if let Some(rest) = arg.strip_prefix("--resume=") {
                let id = rest.trim();
                (!id.is_empty()).then_some(id)
            } else if arg == "--resume" {
                match args.get(idx + 1).copied() {
                    Some(next) if !next.starts_with('-') => {
                        idx += 1;
                        let id = next.trim();
                        (!id.is_empty()).then_some(id)
                    }
                    _ => None,
                }
            } else {
                None
            };
            last_resume = Some(explicit);
            idx += 1;
            continue;
        }
        seen_app_arg = true;
        idx += 1;
    }

    if !backend.is_none_or(|value| value == "dsh") {
        return ParsedTuiArgs::ForeignBackend;
    }
    ParsedTuiArgs::Interactive {
        resume_id: last_resume.flatten().map(AgentSessionId::from),
    }
}

impl SessionCapability for DeepSeekAdapter {
    fn discover_local_sessions(
        &self,
        workspaces: &[&Path],
        login_env: &BTreeMap<String, String>,
    ) -> Vec<LocalSessionObservation> {
        session::discover(workspaces, login_env)
    }

    fn locate_session(
        &self,
        session_id: &AgentSessionId,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::session::LocalSessionLookup {
        session::locate_session(session_id, login_env)
    }

    fn local_conversation_present(
        &self,
        session_id: &AgentSessionId,
        _cwd: &Path,
        login_env: &BTreeMap<String, String>,
    ) -> Option<bool> {
        session::local_conversation_present(session_id, login_env)
    }

    fn resumed_session_id_from_cmdline(&self, cmdline: &str) -> Option<AgentSessionId> {
        if crate::proc::command::effective_program_info(cmdline).from_exec_wrapper {
            return None;
        }
        let argv = crate::proc::command::effective_argv(cmdline);
        let program = argv.words.first()?;
        let base = Path::new(program).file_name()?.to_str()?;
        if !DEEPSEEK_SPEC.launches_as(base) {
            return None;
        }
        match classify_tui_args(argv.words.get(1..).unwrap_or(&[])) {
            ParsedTuiArgs::Interactive { resume_id } => resume_id,
            ParsedTuiArgs::NonInteractive | ParsedTuiArgs::ForeignBackend => None,
        }
    }
}

impl TranscriptCapability for DeepSeekAdapter {
    fn read_transcript_messages(
        &self,
        path: &Path,
        session_id: Option<&AgentSessionId>,
    ) -> io::Result<Vec<TranscriptMessage>> {
        transcript::read_messages(path, session_id)
    }

    fn transcript_position(
        &self,
        path: &Path,
        session_id: Option<&AgentSessionId>,
    ) -> Option<TranscriptPosition> {
        transcript::position(path, session_id)
    }

    fn read_assistant_transcript_page(
        &self,
        path: &Path,
        session_id: Option<&AgentSessionId>,
        position: TranscriptPosition,
    ) -> Option<TranscriptPage> {
        transcript::read_assistant_page(path, session_id, position)
    }

    fn session_turns(
        &self,
        path: &Path,
        messages: &[TranscriptMessage],
        entries: &[crate::agents::spending::CachedEntry],
        session_id: &str,
        session_open: bool,
        prices: &crate::agents::pricing::PriceBook,
    ) -> Vec<crate::agents::turns::TurnRecord> {
        spend::session_turns(path, messages, entries, session_id, session_open, prices)
    }
}

impl ContextCapability for DeepSeekAdapter {
    fn local_context_refresh(
        &self,
        _trigger: RefreshTrigger<'_>,
        ctx: &LocalContextRefreshCtx<'_>,
    ) -> Option<LocalContextRefresh> {
        // Gate known paths by stat before opening so unchanged ticks avoid file opens and
        // zstd frame decodes; full-read header verification rejects wrong-session paths and
        // falls back to locating the session by id.
        let mut hints = [ctx.current_transcript_path, ctx.prior_transcript_path];
        if hints[0] == hints[1] {
            hints[1] = None;
        }
        for path in hints.into_iter().flatten().map(Path::new) {
            match refresh_from_path(path, ctx) {
                RefreshPathOutcome::Refreshed(refresh) => return Some(*refresh),
                RefreshPathOutcome::Unchanged => return None,
                RefreshPathOutcome::Miss => {}
            }
        }
        let path = self.session_transcript(ctx.agent_id, None, ctx.login_env)?;
        match refresh_from_path(&path, ctx) {
            RefreshPathOutcome::Refreshed(refresh) => Some(*refresh),
            RefreshPathOutcome::Unchanged | RefreshPathOutcome::Miss => None,
        }
    }

    fn observe_context(&self, source: &str, payload: &Value) -> Option<ContextObservation> {
        let parsed: payloads::DeepSeekHookPayload = decode_or_default(payload);
        observe_context_from(source, &parsed)
    }
}

fn trimmed(value: &Option<String>) -> Option<String> {
    value.as_deref().and_then(non_empty_trimmed)
}

fn observe_context_from(
    source: &str,
    parsed: &payloads::DeepSeekHookPayload,
) -> Option<ContextObservation> {
    let agent_version = trimmed(&parsed.agent_version)?;
    let session_id = trimmed(&parsed.parent_session_id).or_else(|| trimmed(&parsed.session_id))?;
    let context = AgentContext {
        agent_version: Some(agent_version),
        ..AgentContext::new(source, Timestamp::now())
    };
    ContextObservation::new(session_id, context)
}

enum RefreshPathOutcome {
    Refreshed(Box<LocalContextRefresh>),
    Unchanged,
    Miss,
}

fn refresh_from_path(path: &Path, ctx: &LocalContextRefreshCtx<'_>) -> RefreshPathOutcome {
    if !log::is_regular_file(path) {
        return RefreshPathOutcome::Miss;
    }
    let Some(mut stat) = TranscriptStat::from_path(path) else {
        return RefreshPathOutcome::Miss;
    };
    let same_prior = ctx.prior_transcript_path.map(Path::new) == Some(path);
    let prior_fold = same_prior.then_some(ctx.prior_spend_fold).flatten();
    if let Some(prior) = prior_fold {
        stat.companion = spend::companion_stat(path, prior);
    }
    let reprice_only = if same_prior
        && ctx.changed_transcript(stat).is_none()
        && let Some(prior) = prior_fold
    {
        if !prior.has_unpriced() {
            return RefreshPathOutcome::Unchanged;
        }
        let (_, book_fingerprint) =
            pricing::cached_book_with_fingerprint(ctx.shared_pricing_cache_path);
        if !prior.needs_reprice(book_fingerprint.as_deref()) {
            return RefreshPathOutcome::Unchanged;
        }
        true
    } else {
        false
    };
    let Some(session_log) = log::read_session_log(path) else {
        return RefreshPathOutcome::Miss;
    };
    if session_log.header.id != ctx.agent_id {
        return RefreshPathOutcome::Miss;
    }
    let mut patch = if reprice_only {
        LocalContextPatch::default()
    } else {
        context::refresh_context(&session_log)
    };
    let (fold, cost, companion) =
        spend::fold_live_session(path, &session_log, stat.len, ctx.shared_pricing_cache_path);
    stat.companion = companion;
    patch.cost = cost.map_or(FieldPatch::Keep, FieldPatch::Set);
    RefreshPathOutcome::Refreshed(Box::new(LocalContextRefresh {
        context: patch,
        transcript_path: Some(path.to_string_lossy().into_owned()),
        transcript_stat: Some(stat),
        spend_fold: FieldPatch::Set(fold),
        ..LocalContextRefresh::default()
    }))
}

impl SpendingCapability for DeepSeekAdapter {
    fn spending_sources(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<crate::agents::spending::SpendingSource> {
        spend::spending_sources(login_env)
    }

    fn session_spend_transcripts(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Vec<PathBuf> {
        spend::session_spend_transcripts(session_id, prior_path, login_env)
    }

    fn session_transcript(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        session::session_transcript(session_id, prior_path, login_env)
    }

    fn parse_spend(
        &self,
        path: &Path,
        resume: Option<&crate::agents::spending::SpendCursor>,
        prices: &crate::agents::pricing::PriceBook,
    ) -> crate::agents::spending::SpendParse {
        spend::parse(path, resume, prices)
    }
}

impl HookCapability for DeepSeekAdapter {
    fn decode_hook(
        &self,
        event_name: &str,
        payload: &Value,
        login_env: &BTreeMap<String, String>,
    ) -> Result<HookOutput> {
        let parsed: payloads::DeepSeekHookPayload = decode_or_default(payload);
        let ask_kind = match event_name {
            "approval_request" => Some(AskKind::Permission),
            "user_questions_request" => Some(match parsed.ask_kind.as_deref() {
                Some("plan_approval") => AskKind::PlanApproval,
                Some("permission") => AskKind::Permission,
                _ => AskKind::Question,
            }),
            _ => None,
        };
        let mut decoded = decode_catalog_hook(DEEPSEEK_HOOKS, event_name, ask_kind);
        let worktree = optional_payload_string(payload, &["worktree_path", "cwd"]);

        if matches!(event_name, "subagent_start" | "subagent_end") {
            let parent_hint = parsed
                .parent_session_id
                .as_deref()
                .or(parsed.session_id.as_deref());
            match resolve_subagent_identity(
                self.spec().kind,
                event_name,
                parsed.child_id.as_deref(),
                parent_hint,
                payload,
            ) {
                SubagentIdentity::Resolved {
                    agent_id,
                    parent_agent_id,
                } => {
                    decoded.set_routing(
                        HookRouting::split(Some(agent_id.clone()), Some(parent_agent_id.clone()))
                            .with_worktree(worktree),
                    );
                    decoded.set_observed_context(observe_context_from(self.spec().kind, &parsed));
                    let (signal, subagent_outcome) = if event_name == "subagent_start" {
                        (LifecycleSignal::SubagentStarted, None)
                    } else {
                        decoded.set_final_message(trimmed(&parsed.last_assistant_message));
                        let outcome = match parsed.stop_reason.as_deref() {
                            Some("error" | "max-tokens" | "refusal") => {
                                Some(crate::agents::SubagentOutcome::Failed)
                            }
                            Some("aborted") => Some(crate::agents::SubagentOutcome::Cancelled),
                            Some("completed") => Some(crate::agents::SubagentOutcome::Succeeded),
                            _ => None,
                        };
                        (
                            LifecycleSignal::SubagentStopped {
                                errored: outcome == Some(crate::agents::SubagentOutcome::Failed),
                            },
                            outcome,
                        )
                    };
                    let mut observation = AgentLifecycleObservation::new(Some(agent_id), signal)
                        .with_worktree_from_payload(payload);
                    observation.parent_agent_id = Some(parent_agent_id);
                    observation.subagent_outcome = subagent_outcome;
                    decoded.attach_lifecycle(observation);
                }
                SubagentIdentity::Quarantined => {
                    decoded.set_routing(
                        HookRouting::session(
                            parent_hint
                                .and_then(non_empty_trimmed)
                                .map(AgentSessionId::from),
                        )
                        .with_worktree(worktree),
                    );
                }
            }
            return Ok(decoded);
        }

        let session_id = trimmed(&parsed.session_id);
        decoded.set_routing(
            HookRouting::session(session_id.as_deref().map(AgentSessionId::from))
                .with_worktree(worktree),
        );
        decoded.set_observed_context(observe_context_from(self.spec().kind, &parsed));

        let Some(session_id) = session_id else {
            return Ok(decoded);
        };
        let turn_id = parsed.turn.map(|turn| turn.to_string());
        let is_state_snapshot = parsed.state_snapshot == Some(true);
        let mut turn_prompt = None;
        let awaiting = |kind, native_key, permission_tool| LifecycleSignal::AwaitingInput {
            kind,
            ask_id: None,
            detail: None,
            extra_questions: 0,
            native_key,
            granted_mode: None,
            permission_tool,
            plan_excerpt: None,
        };
        let signal = match event_name {
            "session_start" => LifecycleSignal::Registered,
            "turn_start" => {
                turn_prompt = SanitizedPrompt::new(parsed.prompt.as_deref());
                if is_state_snapshot && turn_prompt.is_none() {
                    return Ok(decoded);
                }
                LifecycleSignal::TurnStarted { turn_id }
            }
            "tool_start" => {
                decoded.set_tool_start(crate::agent_activity::ToolUse::name_only(
                    parsed.tool_name.as_deref(),
                ));
                LifecycleSignal::ToolUsed {
                    effect: self.spec().tool_effect(payload),
                    name: None,
                    native_key: Some(
                        trimmed(&parsed.call_id)
                            .unwrap_or_else(|| "deepseek:tool_start".to_owned()),
                    ),
                    turn_id: None,
                }
            }
            "tool_end" => LifecycleSignal::ToolUsed {
                effect: if parsed.is_error == Some(true) {
                    ToolEffect::Observed
                } else {
                    self.spec().tool_effect(payload)
                },
                name: trimmed(&parsed.tool_name),
                native_key: Some(
                    trimmed(&parsed.call_id).unwrap_or_else(|| "deepseek:tool_end".to_owned()),
                ),
                turn_id: None,
            },
            "approval_request" => {
                let detail = session::format_approval_detail(
                    parsed.tool_name.as_deref(),
                    payload.get("reason").and_then(Value::as_str),
                );
                decoded.set_ask(Vec::new(), detail);
                awaiting(
                    AskKind::Permission,
                    trimmed(&parsed.call_id),
                    crate::agent_activity::ToolUse::name_only(parsed.tool_name.as_deref()),
                )
            }
            "approval_resolved" => LifecycleSignal::AskResolved {
                native_key: trimmed(&parsed.call_id),
            },
            "user_questions_request" => {
                let kind = ask_kind.unwrap_or(AskKind::Question);
                let questions =
                    question::questions(payload, question::PreviewPolicy::None).unwrap_or_default();
                let total = questions.len();
                decoded.set_ask_with_total(
                    questions.into_iter().take(4).collect(),
                    total,
                    trimmed(&parsed.detail),
                );
                awaiting(kind, trimmed(&parsed.request_id), None)
            }
            "user_questions_resolved" => LifecycleSignal::AskResolved {
                native_key: trimmed(&parsed.request_id),
            },
            "compaction_start" => LifecycleSignal::Compacting,
            "compaction_end" => LifecycleSignal::CompactionEnded {
                auto: parsed.auto,
                failed: parsed.failed.unwrap_or(false),
                echo: false,
            },
            "turn_end" => {
                decoded.set_final_message(trimmed(&parsed.last_assistant_message));
                match log::parse_turn_end_reason(Some(payload)) {
                    log::TurnEndOutcome::Completed => LifecycleSignal::TurnEnded {
                        errored: false,
                        parked_on_background: false,
                        turn_id,
                    },
                    log::TurnEndOutcome::Idle => LifecycleSignal::TurnInterrupted { turn_id },
                    log::TurnEndOutcome::Failed(label) => {
                        decoded.set_turn_error(Some(AgentTurnError {
                            ended_turn: true,
                            class: TurnErrorClass::Failed,
                            at: Timestamp::now(),
                            label,
                            model: None,
                            refill_at: None,
                        }));
                        LifecycleSignal::TurnEnded {
                            errored: true,
                            parked_on_background: false,
                            turn_id,
                        }
                    }
                }
            }
            "session_end" => LifecycleSignal::Ended,
            _ => return Ok(decoded),
        };

        let mut observation =
            AgentLifecycleObservation::new(Some(AgentSessionId::from(session_id.as_str())), signal)
                .with_worktree_from_payload(payload);
        if event_name == "session_start" {
            observation.origin = if parsed.forked == Some(true) {
                Some(SessionOrigin::Forked)
            } else if parsed.source.as_deref() != Some("resume") {
                Some(SessionOrigin::Fresh)
            } else {
                None
            };
        }
        if event_name == "turn_start" {
            if is_state_snapshot {
                observation.state_snapshot = Some(true);
            } else {
                observation.task = turn_prompt.as_deref().map(str::to_owned);
            }
            observation.prompt = turn_prompt;
        }
        if matches!(event_name, "session_start" | "turn_end" | "session_end") {
            observation.transcript_path = self
                .session_transcript(&session_id, None, login_env)
                .map(|path| path.to_string_lossy().into_owned());
        }
        decoded.attach_lifecycle(observation);
        Ok(decoded)
    }
}

impl InstallationCapability for DeepSeekAdapter {
    fn managed_integration(&self) -> Option<&'static dyn ManagedIntegration> {
        Some(&install::MANAGED_INTEGRATION)
    }
}

impl AccountCapability for DeepSeekAdapter {
    fn probe_account(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::account::AccountProbe {
        account::probe(login_env)
    }

    fn account_inputs_stamp(&self, login_env: &BTreeMap<String, String>) -> Option<u64> {
        account::inputs_stamp(login_env)
    }

    fn probe_account_usage(
        &self,
        login_env: &BTreeMap<String, String>,
    ) -> crate::agents::AccountUsageProbe {
        account::probe_usage(login_env)
    }

    fn reads_unmetered_usage(&self) -> bool {
        true
    }
}

// Capabilities this adapter has no wiring for; every method keeps its default.
impl RuntimeControlCapability for DeepSeekAdapter {}
