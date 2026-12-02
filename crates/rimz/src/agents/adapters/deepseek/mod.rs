//! DeepSeek (`dsh-tui`) built-in adapter: kind, pane recognition, and
//! session-log-derived discovery and lifecycle.

mod log;
mod session;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::agents::LocalSessionObservation;
use crate::agents::capabilities::*;
use crate::agents::definition::*;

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
        transcript_tail_context: false,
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
    plan_approval: ConcernCoverage::Unsupported {
        reason: "no plan-approval hook or durable record",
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
    context_usage: ConcernCoverage::Unsupported {
        reason: "session-log context refresh is not wired yet",
    },
    realtime_cost: ConcernCoverage::Unsupported {
        reason: "session spend and pricing are not wired yet",
    },
    rich_context: ConcernCoverage::Unsupported {
        reason: "model, effort, and context window refresh are not wired yet",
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
    live: CapabilityLevel::Unsupported {
        reason: "model, context fill, and live cost are not wired yet",
    },
    history: CapabilityLevel::Unsupported {
        reason: "session history and account spend are not wired yet",
    },
    account: CapabilityLevel::Unsupported {
        reason: "account sign-in and usage probes are not wired yet",
    },
    ask: CapabilityLevel::Partial {
        shows: "pending tool approvals and ask_user_question calls raise waiting and route to the pane",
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
        via: "unresolved approval/asked or ask_user_question tool/call in session.v4.jsonl[.zstd]",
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

    fn is_interactive_process(&self, command: &str) -> bool {
        // RimZ's `rimz agents exec deepseek` wrapper launches the interactive TUI
        // only, and its own flags are not dsh-tui's.
        if crate::proc::command::effective_program_info(command).from_exec_wrapper {
            return true;
        }
        let argv = crate::proc::command::effective_argv(command);
        let args = argv.words.get(1..).unwrap_or(&[]);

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
            return false;
        }

        // Stage 2: leading DSH host prefix before `--` or the first non-host token.
        let mut idx = 0;
        while idx < args.len() {
            let arg = args[idx];
            if arg == "--" {
                break;
            }
            if matches!(
                arg,
                "--dump-config"
                    | "--dump-default-config"
                    | "--dump-config-schema"
                    | "-V"
                    | "--version"
            ) {
                return false;
            }
            if matches!(arg, "--profile" | "--from-default-profile" | "--patch") {
                idx += 2;
                continue;
            }
            if arg.starts_with("--profile=")
                || arg.starts_with("--from-default-profile=")
                || arg.starts_with("--patch=")
            {
                idx += 1;
                continue;
            }
            break;
        }

        // Stage 3: scan for `--backend` anywhere before `--`; last value wins,
        // and any non-`dsh` or missing value means another backend owns the session.
        let mut backend: Option<&str> = None;
        let mut scan = idx;
        while scan < args.len() {
            let arg = args[scan];
            if arg == "--" {
                break;
            }
            if arg == "--backend" {
                match args.get(scan + 1).copied() {
                    Some(value) if !value.is_empty() && value != "--" => {
                        backend = Some(value);
                        scan += 2;
                        continue;
                    }
                    _ => return false,
                }
            }
            if let Some(value) = arg.strip_prefix("--backend=") {
                if value.is_empty() {
                    return false;
                }
                backend = Some(value);
            }
            scan += 1;
        }
        backend.is_none_or(|value| value == "dsh")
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
}

// Capabilities this adapter has no wiring for; every method keeps its default.
impl AccountCapability for DeepSeekAdapter {}
impl ContextCapability for DeepSeekAdapter {}
impl HookCapability for DeepSeekAdapter {}
impl InstallationCapability for DeepSeekAdapter {}
impl RuntimeControlCapability for DeepSeekAdapter {}
impl SpendingCapability for DeepSeekAdapter {}
impl TranscriptCapability for DeepSeekAdapter {}
