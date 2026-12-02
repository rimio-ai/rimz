//! DeepSeek (`dsh-tui`) built-in adapter: kind, pane recognition, and
//! session-log-derived discovery, lifecycle, resume, history, and context fill.

mod context;
mod log;
mod session;
mod transcript;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use crate::agents::capabilities::*;
use crate::agents::definition::*;
use crate::agents::{
    LocalContextRefresh, LocalContextRefreshCtx, LocalSessionObservation, RefreshTrigger,
    TranscriptMessage, TranscriptPage, TranscriptPosition, TranscriptStat,
};
use crate::ids::AgentSessionId;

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
    sub_providers: &[],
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
        hook_context: None,
        prompt_context: false,
        native_ask_ui: true,
        permission_before_auto_review: false,
        transcript_tail_context: true,
        context_lags_compaction: false,
        lifecycle_reports_fill: false,
        registers_lazily: true,
        reports_start_on_resume: false,
        local_session_discovery: LocalSessionDiscovery::FullScan,
        daemon_hooked_sessions: false,
        direct_account_usage: false,
        same_pane_session: crate::agents::SamePaneSessionPolicy::KeepPrimary,
        remote_control: RemoteControlCapability {
            pane_sessions: false,
            background_sessions: false,
        },
        request_start_record: RequestStartRecord::Unrecorded,
    },
    coverage: DEEPSEEK_COVERAGE,
    user_coverage: DEEPSEEK_USER_COVERAGE,
    lifecycle_hooks: DEEPSEEK_LIFECYCLE_HOOKS,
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
        ..LaunchSpec::EMPTY
    },
};

const DEEPSEEK_COVERAGE: CoverageAnnotations = CoverageAnnotations {
    turn_lifecycle: ConcernCoverage::Partial {
        via: "dsh session.v4.jsonl[.zstd] turn/start and turn/end records",
        gap: "no turn-start hook to acknowledge messages, so rimz message is refused; turn ends trail dsh's 200 ms flush window and crashed turns stay open until resume",
    },
    permission: ConcernCoverage::Partial {
        via: "unresolved approval/asked records in session.v4.jsonl[.zstd]",
        gap: "waiting shows on the card after log flush; answer in DeepSeek's pane",
    },
    plan_approval: ConcernCoverage::Partial {
        via: "unresolved exit_plan_mode tool/call records in session.v4.jsonl[.zstd]",
        gap: "waiting shows on the card; answer in DeepSeek's pane and nothing enters rimz asks",
    },
    user_question: ConcernCoverage::Partial {
        via: "unresolved ask_user_question tool/call records in session.v4.jsonl[.zstd]",
        gap: "answer in DeepSeek's pane; timed mode clears once its pending tool/result lands and nothing enters rimz asks",
    },
    answer: ConcernCoverage::Unsupported {
        reason: "native prompt choreography is not mapped",
    },
    compaction: ConcernCoverage::Unsupported {
        reason: "no compaction hook wired yet",
    },
    subagents: ConcernCoverage::Unsupported {
        reason: "subagent hooks and child cards are not wired yet",
    },
    launch_reminders: ConcernCoverage::Unsupported {
        reason: "no launch reminder channel wired yet",
    },
    background_parking: ConcernCoverage::Unsupported {
        reason: "no background-task parking signal",
    },
    background_shells: ConcernCoverage::Unsupported {
        reason: "background shells are not mapped",
    },
    session_end: ConcernCoverage::Partial {
        via: "pane liveness and rollup reaper",
        gap: "no native session-end hook",
    },
    idle_notification: ConcernCoverage::Partial {
        via: "turn/end records in session.v4.jsonl[.zstd]",
        gap: "no native idle notification event; waits for dsh's 200 ms log flush",
    },
    context_usage: ConcernCoverage::Wired {
        via: "dsh session.v4.jsonl[.zstd] assistant/message.usage and request/context.contextWindow",
    },
    realtime_cost: ConcernCoverage::Unsupported {
        reason: "session spend and pricing are not wired yet",
    },
    rich_context: ConcernCoverage::Partial {
        via: "model, effort, and context window from session.v4.jsonl[.zstd]",
        gap: "no push transport or session title wiring",
    },
    hook_install: ConcernCoverage::Unsupported {
        reason: "in-process dsh plugin is not wired yet",
    },
    account_spend: ConcernCoverage::Unsupported {
        reason: "account probe and spend aggregation are not wired yet",
    },
    tool_stats: ConcernCoverage::Unsupported {
        reason: "tool statistics are not wired yet",
    },
    remote_control: ConcernCoverage::Unsupported {
        reason: "no stock-TUI remote-control surface",
    },
};

const DEEPSEEK_USER_COVERAGE: UserCoverage = UserCoverage {
    state: CapabilityLevel::Partial {
        shows: "the card follows turns, editing activity, and failures from the session log",
        limit: "no live hooks yet, so turn ends trail dsh's 200 ms flush window",
    },
    live: CapabilityLevel::Partial {
        shows: "model, effort, and context fill from the session log",
        limit: "no live dollar spend yet and fill clears after compaction until the next turn",
    },
    history: CapabilityLevel::Partial {
        shows: "live sessions read end to end from the compressed log",
        limit: "no post-exit history, tokens, or dollars until hooks and spend land",
    },
    account: CapabilityLevel::Unsupported {
        reason: "account sign-in and usage probes are not wired yet",
    },
    ask: CapabilityLevel::Partial {
        shows: "pending tool approvals, exit_plan_mode reviews, and ask_user_question calls raise waiting and route to the pane",
        limit: "answer in DeepSeek's own UI; timed ask_user_question clears once its pending tool/result lands and rimz asks stays empty",
    },
    subagents: CapabilityLevel::Unsupported {
        reason: "child sessions are skipped until subagent hooks land",
    },
};

const DEEPSEEK_LIFECYCLE_HOOKS: LifecycleAnnotations = LifecycleAnnotations {
    registered: HookCoverage::Derived {
        via: "dsh session.v4.jsonl[.zstd] header discovery",
        gap: "session directory appears only once dsh writes its first turn",
    },
    turn_started: HookCoverage::Derived {
        via: "dsh session.v4.jsonl[.zstd] turn/start",
        gap: "log-derived with no native hook",
    },
    turn_ended: HookCoverage::Derived {
        via: "dsh session.v4.jsonl[.zstd] turn/end",
        gap: "waits for dsh's 200 ms flush window; crashed turns stay open until resume",
    },
    tool_used: HookCoverage::Derived {
        via: "dsh session.v4.jsonl[.zstd] tool/call",
        gap: "drives acting phase for file edits only; no native tool hook",
    },
    awaiting_input: HookCoverage::Derived {
        via: "unresolved approval/asked, ask_user_question, or exit_plan_mode tool/call in session.v4.jsonl[.zstd]",
        gap: "pane-only native waits; no native ask hook or RimZ answer route",
    },
    subagent_started: HookCoverage::Absent {
        reason: "subagent hooks are not wired yet",
    },
    subagent_stopped: HookCoverage::Absent {
        reason: "subagent hooks are not wired yet",
    },
    compacting: HookCoverage::Absent {
        reason: "no compaction hook wired yet",
    },
    compaction_ended: HookCoverage::Absent {
        reason: "no compaction hook wired yet",
    },
    ended: HookCoverage::Derived {
        via: "pane liveness and rollup reaper",
        gap: "no native session-end hook",
    },
    lost: HookCoverage::Derived {
        via: "rimz exec wrapper",
        gap: "no native hook reports mux-session death",
    },
};

#[derive(Clone, Debug, Default)]
pub(in crate::agents) struct DeepSeekAdapter;

impl CoreCapability for DeepSeekAdapter {
    fn spec(&self) -> &'static AgentSpec {
        &DEEPSEEK_SPEC
    }

    #[cfg(test)]
    fn conformance(&self) -> crate::agents::AdapterConformance {
        crate::agents::AdapterConformance {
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
        let home = env
            .get("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| crate::utils::path::normalize_path_lexical(Path::new(home)));
        env.get("DSH_HOME")
            .filter(|value| !value.is_empty())
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .map(crate::utils::path::normalize_path_lexical)
            .filter(|path| {
                path.parent().is_some() && !home.as_ref().is_some_and(|home| home.starts_with(path))
            })
            .or_else(|| home.map(|home| home.join(".dsh")))
    }

    fn skills_home(&self, _env: &BTreeMap<String, String>) -> Option<PathBuf> {
        None
    }

    fn project_skills(&self) -> ProjectSkills {
        ProjectSkills::Native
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
        parse_tui_args(args).is_some()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ParsedTuiArgs {
    Interactive { resume_id: Option<AgentSessionId> },
    NonInteractive,
    ForeignBackend,
}

/// Parse `dsh-tui` / `dst` interactive arguments following `bin/dsh-tui.js`.
/// Returns `None` when the invocation routes to a non-interactive subcommand,
/// host dump/version switch, or non-`dsh` backend; otherwise `Some(explicit_resume_id)`.
fn parse_tui_args(args: &[&str]) -> Option<Option<AgentSessionId>> {
    match classify_tui_args(args) {
        ParsedTuiArgs::Interactive { resume_id } => Some(resume_id),
        ParsedTuiArgs::NonInteractive | ParsedTuiArgs::ForeignBackend => None,
    }
}

/// Classify `dsh-tui` / `dst` arguments following `bin/dsh-tui.js`, distinguishing
/// a non-`dsh` or malformed `--backend` from other non-interactive subcommands.
fn classify_tui_args(args: &[&str]) -> ParsedTuiArgs {
    // Stage 1: exact first-argument subcommand/help/version dispatch in `dsh-tui.js`.
    if let Some(&first) = args.first()
        && first != "--"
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
        parse_tui_args(argv.words.get(1..).unwrap_or(&[]))?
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
    let Some(stat) = TranscriptStat::from_path(path) else {
        return RefreshPathOutcome::Miss;
    };
    let same_prior = ctx.prior_transcript_path.map(Path::new) == Some(path);
    if same_prior && ctx.changed_transcript(stat).is_none() {
        return RefreshPathOutcome::Unchanged;
    }
    let Some(session_log) = log::read_session_log(path) else {
        return RefreshPathOutcome::Miss;
    };
    if session_log.header.id != ctx.agent_id {
        return RefreshPathOutcome::Miss;
    }
    RefreshPathOutcome::Refreshed(Box::new(LocalContextRefresh {
        context: context::refresh_context(&session_log),
        transcript_path: Some(path.to_string_lossy().into_owned()),
        transcript_stat: Some(stat),
        ..LocalContextRefresh::default()
    }))
}

impl SpendingCapability for DeepSeekAdapter {
    fn session_transcript(
        &self,
        session_id: &str,
        prior_path: Option<&Path>,
        login_env: &BTreeMap<String, String>,
    ) -> Option<PathBuf> {
        session::session_transcript(session_id, prior_path, login_env)
    }
}

// Capabilities this adapter has no wiring for; every method keeps its default.
impl AccountCapability for DeepSeekAdapter {}
impl HookCapability for DeepSeekAdapter {}
impl InstallationCapability for DeepSeekAdapter {}
impl RuntimeControlCapability for DeepSeekAdapter {}
