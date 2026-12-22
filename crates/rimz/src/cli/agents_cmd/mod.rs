//! `rimz agents` — command parsing and agent-operation boundaries.

mod attribution;
mod auto_approve;
mod auto_continue;
mod auto_redeem;
mod budget_park;
mod cache_keepalive;
mod call_timeout;
mod ceiling_compact;
mod check;
mod compact;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the palette's launch form is the first caller and has not landed"
    )
)]
pub(in crate::cli) mod draft;
mod exec;
mod explain;
mod fork;
mod hibernate;
mod history;
mod host_relay;
mod idle_compact;
mod idle_stop;
mod launch;
mod launch_resolve;
mod list;
mod logs;
mod mark;
mod molt;
mod orphan_subagent;
mod park_notice;
use rimz::launcher::placement;
mod refresh;
mod refresh_context;
mod refresh_usage;
mod register;
mod report;
mod restart;
mod resume;
mod run_command;
mod run_timeout;
mod runs_lookup;
mod session_step;
mod show;
mod stall_interrupt;
mod stall_notice;
mod stall_nudge;
mod stop;
mod subagent_report;
pub(in crate::cli) mod team_report;
mod top;
mod tune;
mod validate;
mod wait;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};

use super::GlobalFlags;
use super::usage::{UsageError, shell_command};
pub(super) use crate::cli::Ctx;
use crate::cli::supervised;
use placement::{Placement, resolve_fork_placement};
#[cfg(test)]
use rimz::agents::PermissionMode;
use rimz::agents::{AgentState, LifecycleRefreshRequest};
use rimz::harness::AutoContinueRequest;
use rimz::harness::auto_redeem::AutoRedeemRequest;
use rimz::harness::budget::BudgetParkRequest;
use rimz::harness::call_timeout::CallTimeoutRequest;
use rimz::harness::idle_compact::IdleCompactRequest;
use rimz::harness::orphan_sweep::OrphanSubagentRequest;
#[cfg(test)]
use rimz::harness::plan::ResolvedLaunch;
use rimz::harness::plan::{mint_launch_id, validate_agent_name};
use rimz::harness::resume::{PostureDegrade, ResumePosture};
use rimz::harness::run::SupervisedRunOutcome;
use rimz::harness::run_timeout::RunTimeoutRequest;
use rimz::harness::spec::{Cell, LayoutSpec};
use rimz::ids::{AgentKind, AgentSessionId};
use rimz::mux::{LayoutColumn, LayoutPanes, PaneCmd, own_pane_id};
use rimz::room::{RoomContext, RoomSizing};
use rimz::sidebar::refresh::usage::AccountUsageRefreshRequest;
use rimz::store::run::{RunRecord, RunStatus};
use rimz::store::{
    writer::AgentLaunchIdentity, writer::AgentLaunchName, writer::AgentLaunchRequest,
    writer::AgentLaunchScope,
};
use rimz::workspace::WorkspaceResolver;

use attribution::attribution;
use auto_continue::run_auto_continue;
use auto_redeem::run_auto_redeem;
use budget_park::run_budget_park;
use call_timeout::call_timeout;
use check::{CheckArgs, run_check};
use exec::run_exec;
use fork::{ForkArgs, run_fork};
use history::history_agent;
use idle_compact::run_idle_compact;
use idle_stop::run_idle_stop;
use launch::launch_layout;
use launch_resolve::*;
use list::list_agents;
pub(crate) use list::render_agents_table;
use logs::logs_agent;
pub(in crate::cli) use mark::mark_values;
use molt::{MoltArgs, run_molt};
use orphan_subagent::repair_orphan;
use refresh::{RefreshArgs, run_refresh};
use refresh_usage::run_refresh_usage;
use register::{RegisterArgs, run_register};
use restart::restart_agent;
pub(in crate::cli) use restart::restart_resolved;
use resume::resume_lane;
pub(in crate::cli) use rimz::launcher::stop::newest_run_for_child;
use run_timeout::run_timeout;
pub(in crate::cli) use show::focus_resolved;
use show::{focus_agent, show_agent};
pub(in crate::cli) use stop::{
    StopTerms, TabClose, offers_resume, report_stop, resume_worktree_name, stop_resolved,
    stop_resolved_with, stop_room, stop_run_agent,
};
use stop::{WhenIdle, parse_when_idle, stop_agent};
use supervised::OutputFormat;
use supervised::run::{run_print, run_supervised};
use top::{TopArgs, run_top};
use tune::{BudgetArgs, TuneArgs, run_tune};
pub(in crate::cli) use wait::wait_agent;
use wait::wait_references;

fn format_labels(labels: &BTreeSet<String>) -> String {
    labels
        .iter()
        .map(|label| serde_json::to_string(label).unwrap_or_else(|_| format!("\"{label}\"")))
        .collect::<Vec<_>>()
        .join(", ")
}

fn read_heartbeat_agents(
    ctx: &Ctx,
) -> std::result::Result<(Vec<AgentState>, jiff::Timestamp), rimz::store::StoreErr> {
    let mut audit = ctx.store.runtime_projection(rimz::RuntimeScope::Audit)?;
    rimz::store::agent_context::attach_rest_certificates(ctx.runtime(), audit.agents.iter_mut());
    let heartbeats = rimz::agent_activity::read_for_keys(
        ctx.runtime(),
        audit
            .agents
            .iter()
            .map(|agent| (agent.kind.as_str(), agent.agent_id.as_str())),
    );
    let now = jiff::Timestamp::now();
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        ctx.workspace.workspace_id.clone(),
        audit.agents,
        now,
    )
    .with_agent_activity(&heartbeats);
    Ok((Arc::unwrap_or_clone(snapshot.agents), now))
}

fn resolve_live_or_audit(
    store: &rimz::Store,
    workspace: &rimz::ResolvedWorkspace,
    runtime: &rimz::RuntimePaths,
    snapshot: &rimz::store::snapshot::SidebarSnapshot,
    reference: &str,
    channel: &rimz::address::AddressContext,
) -> Result<(AgentState, bool)> {
    let live_error =
        match super::resolve_agent_one_unhinted(Some(store), snapshot, reference, None, channel) {
            Ok(agent) => {
                return Ok((agent.clone(), true));
            }
            Err(error) if super::resolution_missed(&error) => error,
            Err(error) => return Err(error),
        };
    match show::resolve_audit_agent(store, workspace, runtime, reference, channel)? {
        Some(agent) => Ok((agent, false)),
        None => super::resolve_hint(reference, Err(live_error)),
    }
}

/// Refuses to relaunch an agent that is the launch of a step a workflow run still holds.
fn refuse_held_step(store: &rimz::Store, agent: &AgentState) -> Result<()> {
    let runs = rimz::harness::run::list(store.paths())?;
    let held = rimz::harness::run::held_step_run(store.paths(), &runs, agent)?;
    if let Some(pin) = held.and_then(|run| run.workflow_step.as_ref()) {
        let (run, step) = (&pin.run, pin.step);
        bail!(
            "agent is the launch of step {step} of workflow run `{run}`, which still holds it; \
             cancel the run with `rimz workflow cancel {run}`, then `rimz workflow resume {run}` \
             runs it again"
        );
    }
    Ok(())
}

const CHILD_SIGNAL_GRACE: Duration = Duration::from_millis(300);
const CHILD_WAIT_POLL: Duration = Duration::from_millis(25);
const RUN_MONITOR_POLL: Duration = Duration::from_millis(250);
const RUN_EXIT_TERMINAL_GRACE: Duration = Duration::from_millis(500);
static CLEANUP_SIGNAL_RECEIVED: OnceLock<Arc<AtomicBool>> = OnceLock::new();
static INTERRUPT_SIGNAL_RECEIVED: OnceLock<Arc<AtomicBool>> = OnceLock::new();

type LaunchIdentity = AgentLaunchIdentity;

#[derive(Debug, Default, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct AgentsArgs {
    #[command(subcommand)]
    command: Option<AgentsSubcmd>,
    #[command(flatten)]
    pub(crate) launch: AgentLaunchArgs,
    /// Retired listing flag, kept so the no-verb refusal can echo it into `list`.
    #[arg(long, hide = true, conflicts_with_all = ["spec", "worktree"])]
    all: bool,
    /// Retired listing flag, kept so the no-verb refusal can echo it into `list`.
    #[arg(long, hide = true)]
    json: bool,
}

#[derive(Debug, Default, PartialEq, Args)]
pub(crate) struct CohortLaunchArgs {
    /// Seed launched cards' descriptions until agents name their own sessions.
    #[arg(long, value_name = "TEXT")]
    pub(crate) description: Option<String>,
    /// Use a RimZ-owned worktree. NAME creates or checks an existing tree; bare -w generates a
    /// name. Give NAME without a leading #.
    ///
    /// For channel #feat-a, pass -w feat-a. With shell comments enabled, -w #feat-a becomes
    /// bare -w and generates a name; quoting #feat-a still passes an invalid worktree name.
    #[arg(
        long,
        short = 'w',
        value_name = "NAME",
        num_args = 0..=1,
        default_missing_value = "",
        conflicts_with = "channel",
        add = clap_complete::ArgValueCandidates::new(crate::cli::complete::worktrees)
    )]
    pub(crate) worktree: Option<String>,
    /// Retired; check the PR out with `rimz worktree new --from-pr <PR>`, then launch with `-w`.
    #[arg(
        long = "from-pr",
        value_name = "PR",
        hide = true,
        num_args = 0..=1,
        default_missing_value = "",
        value_parser = clap::builder::UnknownArgumentValueParser::suggest(
            "check the pull request out with `rimz worktree new --from-pr <PR>`, then launch into its tree with `-w NAME`",
        )
    )]
    pub(crate) from_pr: Option<String>,
    /// Launch into the named channel.
    #[arg(
        long,
        value_name = "NAME",
        conflicts_with = "worktree",
        add = clap_complete::ArgValueCandidates::new(crate::cli::complete::channels)
    )]
    pub(crate) channel: Option<String>,
    /// Continue a matching prior cohort, optionally scoped by -w or cwd.
    #[arg(
        long = "continue",
        conflicts_with_all = ["channel", "description", "budget"]
    )]
    pub(crate) continue_cohort: bool,
    /// Launch new sessions in a named worktree even when it holds uncommitted or unlanded work.
    #[arg(long, conflicts_with = "continue_cohort")]
    pub(crate) existing: bool,
    /// Retired; use `--existing` to enter a worktree that holds work.
    #[arg(
        long = "fresh",
        hide = true,
        num_args = 0..=1,
        default_missing_value = "",
        value_parser = clap::builder::UnknownArgumentValueParser::suggest(
            "use --existing to launch new sessions into an existing worktree that holds work",
        )
    )]
    pub(crate) fresh: Option<String>,
    /// Cap each member's spend for the session (`5`) or local day (`20/day`).
    #[arg(long, value_name = "AMOUNT[/day]")]
    pub(crate) budget: Option<rimz::harness::budget::BudgetSpec>,
    /// Launch without taking focus.
    #[arg(long)]
    pub(crate) bg: bool,
    /// Open the launch in a new tab/window instead of the current view.
    #[arg(long)]
    pub(crate) new_tab: bool,
    /// Ask for a report when the launch settles (`--report` / `--report=true`), or drop a one-task
    /// run's report (`--report=false`).
    #[arg(
        long,
        value_name = "true|false",
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true
    )]
    pub(crate) report: Option<bool>,
    /// Retired; launches send no report by default (pass `--report=false` on `--stay false`).
    #[arg(
        long = "detach",
        hide = true,
        num_args = 0..=1,
        default_missing_value = "",
        value_parser = clap::builder::UnknownArgumentValueParser::suggest(
            "launches send no report by default: drop --detach, or pass `--report=false` on `--stay false`",
        )
    )]
    pub(crate) detach: Option<String>,
}

impl CohortLaunchArgs {
    fn validate_existing_worktree(&self) -> Result<()> {
        rimz::launcher::require_named_worktree(self.existing, self.worktree.as_deref())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Args)]
pub(crate) struct LaunchOverrideArgs {
    /// Use this provider's account for this launch or single-provider --continue; the room's
    /// selection is unchanged.
    #[arg(long, value_name = "NAME")]
    pub(crate) account: Option<rimz::ids::LoginName>,
    /// Let the agent ask before tool use where supported.
    #[arg(long, conflicts_with_all = ["auto_approve", "yolo"])]
    pub(crate) ask: bool,
    /// Run in auto-approve mode (delayed press on Claude and Antigravity, yolo on yolo-group
    /// agents, auto elsewhere).
    #[arg(long, conflicts_with = "yolo")]
    pub(crate) auto_approve: bool,
    /// Skip provider permission prompts where supported.
    #[arg(long)]
    pub(crate) yolo: bool,
    /// Model for the agents (switches to that model's provider; Pi/OpenCode profiles keep their
    /// harness); on resume, becomes the saved launch record.
    #[arg(long, value_name = "MODEL", conflicts_with = "tier")]
    pub(crate) model: Option<String>,
    /// Capability tier; on resume, picks a same-provider entry and saves the launch record.
    #[arg(long, value_name = "TIER")]
    pub(crate) tier: Option<rimz::config::tiers::ModelTier>,
    /// Harness to run the agents on (name, alias, or launch variant). Fresh launches also require
    /// `--model` or `--tier` and refuse no-model harnesses (`droid`, `deepseek`); on resume, must
    /// match the session's harness and becomes the saved launch record.
    #[arg(long, value_name = "HARNESS", value_parser = rimz::agents::resolve_harness)]
    pub(crate) harness: Option<rimz::agents::Runtime>,
    #[command(flatten)]
    pub(in crate::cli) _retired_agent: crate::cli::RetiredAgentFlagArg,
    /// Replace each agent's base system prompt with a file's contents.
    #[arg(long, value_name = "PATH")]
    pub(crate) system_prompt_file: Option<PathBuf>,
    /// Append these files in order after the replacement system prompt.
    #[arg(
        long = "append-system-prompt-file",
        value_name = "PATH",
        action = clap::ArgAction::Append
    )]
    pub(crate) append_system_prompt_files: Vec<PathBuf>,
    /// Reasoning effort for the launched agents (provider-specific levels).
    #[arg(long, value_name = "LEVEL")]
    pub(crate) effort: Option<String>,
    /// Launch in the provider's fast mode (Claude, Codex, Amp, Pi on OpenAI).
    /// Resumes replay it.
    #[arg(long, conflicts_with = "no_fast")]
    pub(crate) fast: bool,
    /// Force fast mode off, even where the profile sets `fast`; resumes replay it.
    #[arg(long)]
    pub(crate) no_fast: bool,
    /// Run the launched agents under this isolation instead of machine `agents.isolation`.
    #[arg(long, value_name = "host|scoped|sandbox")]
    pub(crate) isolation: Option<rimz::config::Isolation>,
    /// Extra argv appended to every launched agent cell.
    #[arg(last = true)]
    pub(crate) passthrough: Vec<String>,
}

impl LaunchOverrideArgs {
    /// The fast-mode override: `Some(true)` for `--fast`, `Some(false)` for
    /// `--no-fast`, `None` to keep the profile's setting.
    fn fast_override(&self) -> Option<bool> {
        match (self.fast, self.no_fast) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        }
    }
}

#[derive(Debug, Default, PartialEq, Args)]
struct SessionResumeOverrides {
    /// Ask before tool use where supported (@handle only).
    #[arg(long, conflicts_with_all = ["auto_approve", "yolo"])]
    ask: bool,
    /// Run in auto-approve mode (delayed press on Claude and Antigravity, yolo on yolo-group
    /// agents; @handle only).
    #[arg(long, conflicts_with = "yolo")]
    auto_approve: bool,
    /// Skip provider permission prompts where supported (@handle only).
    #[arg(long)]
    yolo: bool,
    /// Save this model for later resumes (@handle only).
    #[arg(long, value_name = "MODEL", conflicts_with = "tier")]
    model: Option<String>,
    /// Select a same-provider tier and save it (@handle only).
    #[arg(long, value_name = "TIER")]
    tier: Option<rimz::config::tiers::ModelTier>,
    /// Switch to an interface of the session's harness (name, alias, or launch variant) and save
    /// it (@handle only).
    #[arg(long, value_name = "HARNESS", value_parser = rimz::agents::resolve_harness)]
    harness: Option<rimz::agents::Runtime>,
    #[command(flatten)]
    _retired_agent: crate::cli::RetiredAgentFlagArg,
    /// Save this reasoning effort for later resumes (@handle only).
    #[arg(long, value_name = "LEVEL")]
    effort: Option<String>,
    /// Enable provider fast mode and save it (@handle only).
    #[arg(long, conflicts_with = "no_fast")]
    fast: bool,
    /// Disable provider fast mode and save it (@handle only).
    #[arg(long)]
    no_fast: bool,
    /// Replace the session's saved isolation (@handle only).
    #[arg(long, value_name = "host|scoped|sandbox")]
    isolation: Option<rimz::config::Isolation>,
}

impl SessionResumeOverrides {
    fn into_launch_overrides(self) -> LaunchOverrideArgs {
        LaunchOverrideArgs {
            ask: self.ask,
            auto_approve: self.auto_approve,
            yolo: self.yolo,
            model: self.model,
            tier: self.tier,
            harness: self.harness,
            effort: self.effort,
            fast: self.fast,
            no_fast: self.no_fast,
            isolation: self.isolation,
            ..Default::default()
        }
    }
}

mod prompt_arg {
    use clap::Args;

    #[derive(Debug, Default, Args)]
    pub(crate) struct AgentPromptArgs {
        /// Prompt delivered to the layout's leader agent (a team's declared `leader`;
        /// otherwise the first agent cell).
        /// On resume, queued as a user message after reopening.
        #[arg(value_name = "PROMPT")]
        prompt: Option<String>,
        /// Prompt delivered to the layout's leader agent; accepts text starting with `-`.
        #[arg(
            long = "prompt",
            value_name = "TEXT",
            allow_hyphen_values = true,
            conflicts_with = "prompt"
        )]
        prompt_flag: Option<String>,
    }

    impl PartialEq for AgentPromptArgs {
        fn eq(&self, other: &Self) -> bool {
            self.as_deref() == other.as_deref()
        }
    }

    impl AgentPromptArgs {
        pub(crate) fn from_prompt(prompt: Option<String>) -> Self {
            Self {
                prompt,
                prompt_flag: None,
            }
        }

        pub(crate) fn as_deref(&self) -> Option<&str> {
            self.prompt.as_deref().or(self.prompt_flag.as_deref())
        }

        pub(crate) fn as_mut(&mut self) -> Option<&mut String> {
            self.prompt.as_mut().or(self.prompt_flag.as_mut())
        }

        pub(crate) fn take(&mut self) -> Option<String> {
            self.prompt.take().or_else(|| self.prompt_flag.take())
        }
    }
}

#[derive(Debug, Default, PartialEq, Args)]
pub(crate) struct AgentLaunchArgs {
    /// Resume an exact provider session; omit the id to request its session picker.
    #[arg(
        long,
        value_name = "ID",
        num_args = 0..=1,
        value_parser = clap::builder::NonEmptyStringValueParser::new(),
        conflicts_with_all = [
            "continue_cohort", "prompt", "prompt_flag", "channel", "description", "budget",
            "worktree", "existing", "report", "cwd", "name", "print", "account",
            "system_prompt_file", "append_system_prompt_files", "passthrough"
        ]
    )]
    pub(crate) resume: Option<Option<String>>,
    /// Working directory for the launched agent; the room stays the caller's.
    #[arg(long, value_name = "DIR", conflicts_with_all = ["worktree", "continue_cohort", "existing"])]
    pub(crate) cwd: Option<PathBuf>,
    /// Cut a worktree this launch creates from the remote default branch, as team launches do.
    #[arg(
        long,
        requires = "worktree",
        conflicts_with_all = ["continue_cohort", "channel", "cwd"]
    )]
    pub(crate) from_trunk: bool,
    #[arg(skip)]
    pub(crate) add_dirs: Vec<PathBuf>,
    #[arg(skip)]
    pub(crate) empty_dir: bool,
    /// Inline spec, named team, or team role (`claude,codex+term`, `forge.planner`).
    #[arg(
        value_name = "SPEC",
        add = clap_complete::ArgValueCandidates::new(crate::cli::complete::agent_specs)
    )]
    pub(crate) spec: Option<String>,
    #[command(flatten)]
    pub(crate) prompt_arg: prompt_arg::AgentPromptArgs,
    #[command(flatten)]
    pub(crate) cohort: CohortLaunchArgs,
    /// Durable name for a single launched agent.
    #[arg(long, short = 'n', conflicts_with = "continue_cohort")]
    pub(crate) name: Option<String>,
    /// Split the agent into a new pane in the current tab instead of taking
    /// over the current pane. Single agent cell only.
    #[arg(long, conflicts_with = "new_tab")]
    pub(crate) new_pane: bool,
    #[command(flatten)]
    pub(crate) overrides: LaunchOverrideArgs,
    /// Run one supervised agent prompt and print its final answer.
    #[arg(short = 'p', long = "print", conflicts_with = "continue_cohort")]
    pub(crate) print: bool,
    /// Internal lifecycle policy for callers whose child must remain
    /// self-cleaning even when the supervised run blocks.
    #[arg(skip)]
    pub(crate) self_cleanup_on_completion: bool,
    /// Internal launch posture for the `rimz subagents` doorway.
    #[arg(skip)]
    pub(crate) subagent: bool,
    /// Launch SPEC, one profile from subagents/, as a top-level agent.
    #[arg(long, conflicts_with_all = ["resume", "continue_cohort"])]
    pub(crate) subagent_profile: bool,
    /// Internal resume posture for the `rimz teams` doorways: a named lane
    /// matches by recorded lane, and refusals name teams-scene commands.
    #[arg(skip)]
    pub(crate) teams_scene: bool,
    /// Read stdin to EOF as prompt content. With `PROMPT` or `--prompt`, the
    /// instruction goes first and stdin follows inside `<stdin>` tags.
    #[arg(long, conflicts_with_all = ["resume", "continue_cohort"])]
    pub(crate) stdin: bool,
    /// Stop the launch once this long has passed since it opened; a `-p` run then exits 124.
    #[arg(
        long,
        value_parser = rimz::harness::block::timeout,
        conflicts_with_all = ["resume", "continue_cohort"]
    )]
    pub(crate) timeout: Option<Duration>,
    /// How long one launched agent stays: `true` until stopped, `false` for one task (a
    /// background run that closes once a turn ends with nothing owed), or a rest such as `10m`,
    /// after which its first turn end closes it unless you type to it.
    #[arg(
        long,
        value_name = "true|false|DURATION",
        value_parser = |raw: &str| raw.parse::<rimz::harness::block::Stay>(),
        conflicts_with_all = ["print", "resume", "continue_cohort"]
    )]
    pub(crate) stay: Option<rimz::harness::block::Stay>,
    /// The type string the agent's answer must fit, or a path to a file holding one; the agent
    /// hands the answer in with the MCP `submit` tool or `rimz submit`.
    #[arg(long, value_name = "TYPE|PATH", conflicts_with_all = ["resume", "continue_cohort"])]
    pub(crate) schema: Option<String>,
    #[arg(skip)]
    pub(crate) warn: Option<Vec<Duration>>,
    #[arg(skip)]
    pub(crate) grace: Option<Duration>,
    /// Leave the supervised agent pane open after completion.
    #[arg(long, conflicts_with_all = ["resume", "continue_cohort"])]
    pub(crate) keep: bool,
    /// How `--print` renders the supervised run (text, json, stream-json).
    #[arg(long, value_name = "FORMAT", requires = "print")]
    pub(crate) output_format: Option<OutputFormat>,
    /// How a `-p` or `--stay false` run reads the prompt (text prompt plus explicit stdin,
    /// or stream-json on stdin).
    #[arg(long, value_name = "FORMAT", conflicts_with_all = ["resume", "continue_cohort"])]
    pub(crate) input_format: Option<InputFormat>,
    /// Maximum agentic turns for one `-p` or `--stay false` run.
    #[arg(long, value_name = "N", conflicts_with_all = ["resume", "continue_cohort"])]
    pub(crate) max_turns: Option<u32>,
    /// Retry a failed (exit 1) supervised run up to N more times, feeding the previous failure
    /// tail back into the prompt.
    #[arg(long, value_name = "N", requires = "print", conflicts_with = "bg")]
    pub(crate) retries: Option<u32>,
    /// Verify a completed supervised run with a shell command and re-prompt the same session on
    /// failure.
    #[arg(long, value_name = "CMD", requires = "print", conflicts_with = "bg")]
    pub(crate) verify: Option<String>,
    /// Total agent turns allowed while making --verify pass.
    #[arg(long, value_name = "N", requires = "verify")]
    pub(crate) max_attempts: Option<u32>,
}

/// Prompt source for a supervised `--print` run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "kebab-case")]
pub(super) enum InputFormat {
    /// `PROMPT` or `--prompt`, plus stdin when `--stdin` is passed.
    #[default]
    Text,
    /// Stream-json user messages read from stdin until EOF.
    StreamJson,
}

impl AgentLaunchArgs {
    pub(crate) fn prompt(&self) -> Option<&str> {
        self.prompt_arg.as_deref()
    }

    /// Whether the launch has a prompt: one typed, or one a one-task run reads from stdin.
    fn prompted(&self) -> bool {
        self.prompt()
            .is_some_and(|prompt| !prompt.trim().is_empty())
            || self.stdin
            || self.input_format == Some(InputFormat::StreamJson)
    }

    pub(crate) fn prompt_mut(&mut self) -> Option<&mut String> {
        self.prompt_arg.as_mut()
    }

    pub(crate) fn take_prompt(&mut self) -> Option<String> {
        self.prompt_arg.take()
    }

    pub(crate) fn with_prompt(mut self, prompt: Option<String>) -> Self {
        self.prompt_arg = prompt_arg::AgentPromptArgs::from_prompt(prompt);
        self
    }
}

impl AgentsArgs {
    pub(crate) fn from_launch(launch: AgentLaunchArgs) -> Self {
        Self {
            launch,
            ..Default::default()
        }
    }

    /// Whether this parse launches: the `launch` verb, or no verb and a launch spec.
    pub(super) fn is_launch(&self) -> bool {
        match &self.command {
            Some(AgentsSubcmd::Launch(_)) => true,
            Some(_) => false,
            None => self.launch.spec.as_deref().is_some_and(|spec| {
                !spec.trim().is_empty()
                    && top_level_spec_route(spec.trim()) == TopLevelSpecRoute::Launch
            }),
        }
    }

    /// `rimz agents launch <SPEC>`: the explicit verb, whose refusal of an
    /// unresolved name leaves the scene's verbs out of its suggestions.
    pub(crate) fn launch_verb(launch: AgentLaunchArgs) -> Self {
        Self {
            command: Some(AgentsSubcmd::Launch(Box::new(launch))),
            ..Default::default()
        }
    }

    /// Whether this command forwards to the host wrapper when run inside a mount view.
    pub(super) fn forward_spec(&self) -> Option<super::ForwardSpec> {
        let launch_spec = |launch: &AgentLaunchArgs| {
            let wants_stdin = launch.stdin || launch.input_format == Some(InputFormat::StreamJson);
            let is_launch_target = launch.spec.as_deref().is_some_and(|spec| {
                !spec.trim().is_empty()
                    && top_level_spec_route(spec.trim()) == TopLevelSpecRoute::Launch
            });
            let one_task = launch.print || launch.stay == Some(rimz::harness::block::Stay::TurnEnd);
            super::ForwardSpec {
                wants_stdin,
                warn_ignored_stdin: !wants_stdin && is_launch_target && one_task,
                ..super::ForwardSpec::standard()
            }
        };
        match &self.command {
            Some(AgentsSubcmd::Launch(launch)) => Some(launch_spec(launch)),
            Some(AgentsSubcmd::Restart { reference, .. }) => Some(super::ForwardSpec {
                ignore_hangup: true,
                wants_stdin: reference.as_deref() == Some("-"),
                ..super::ForwardSpec::standard()
            }),
            Some(AgentsSubcmd::Molt(args)) => Some(super::ForwardSpec {
                ignore_hangup: true,
                wants_stdin: args.stdin,
                ..super::ForwardSpec::standard()
            }),
            Some(
                AgentsSubcmd::Fork(_)
                | AgentsSubcmd::Resume { .. }
                | AgentsSubcmd::Explain(_)
                | AgentsSubcmd::Validate { .. },
            ) => Some(super::ForwardSpec::standard()),
            Some(_) => None,
            None if self.is_launch() => Some(launch_spec(&self.launch)),
            None => None,
        }
    }

    /// The low-cardinality command label and, for a session-scoped helper, its
    /// session id and agent kind — for the Sentry command scope.
    pub(crate) fn scope(&self) -> (&'static str, Option<&str>, Option<&str>) {
        match &self.command {
            Some(AgentsSubcmd::RefreshContext(args)) => (
                "agents refresh-context",
                Some(args.request.session_id.as_str()),
                Some(args.request.kind.as_str()),
            ),
            _ => ("agents", None, None),
        }
    }
}

#[derive(Debug, Subcommand)]
enum AgentsSubcmd {
    /// Mark agent cards read, unread, or alert.
    Mark(mark::MarkArgs),
    /// Validate the machine's Markdown agent, subagent, and team definitions.
    Validate {
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Launch an agent, inline layout, configured profile, or team.
    #[command(
        group = clap::ArgGroup::new("launch-spec")
            .required(true)
            .args(["spec"])
    )]
    Launch(Box<AgentLaunchArgs>),
    /// Print the launch plan for a profile, team role, or agent seat.
    Explain(explain::ExplainArgs),
    /// Validate one third-party plugin's manifest, probes, and envelopes.
    Check(CheckArgs),
    /// Scaffold or validate a machine-tier third-party agent plugin.
    Register(RegisterArgs),
    /// List agent profiles available to launch.
    Profiles {
        /// Emit JSON.
        #[arg(long)]
        json: bool,
        /// Include each profile's defining file path.
        #[arg(long)]
        path: bool,
        /// Include team role profiles (`<team>.<role>`), listed alone by `rimz teams profiles`.
        #[arg(long)]
        teams: bool,
    },
    /// List agent cards in the current room.
    #[command(aliases = ["ls", "ps"])]
    List {
        /// Scope to one lane: `#channel`, worktree, branch, or directory name.
        #[arg(
            value_name = "SCOPE",
            conflicts_with_all = ["worktree", "all"],
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::scope_names)
        )]
        scope: Option<String>,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
        /// Include every lane, not just the current channel.
        #[arg(long)]
        all: bool,
        /// Filter to one lane by worktree name or path (flag spelling of SCOPE).
        #[arg(
            long,
            short = 'w',
            conflicts_with = "all",
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::worktrees)
        )]
        worktree: Option<String>,
        /// Keep rows matching `field=value` terms; repeatable, `--filter help` lists fields.
        #[arg(
            long = "filter",
            value_name = "QUERY",
            add = clap_complete::ArgValueCompleter::new(crate::cli::complete::filter_terms)
        )]
        filters: Vec<String>,
        /// Print one address per listed agent and nothing else.
        #[arg(short = 'q', long, conflicts_with = "json")]
        quiet: bool,
    },
    /// Show one agent card.
    #[command(alias = "inspect")]
    Show {
        /// Agent to show: @handle, @handle#lane, pet name, or pane id (tmux:%12).
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::agent_refs
        ))]
        reference: String,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
        /// Also capture the agent pane's visible area.
        #[arg(long)]
        capture: bool,
        /// Keep ANSI colors/attributes in the capture.
        #[arg(long, requires = "capture")]
        ansi: bool,
    },
    /// Show the messages to and from one agent (its live screen: rimz agents show --capture)
    Logs {
        /// Whose conversation: @handle[#channel], a session id, or run_<id>. A bare name is read
        /// as @name.
        #[arg(value_name = "TARGET", add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::agent_refs
        ))]
        reference: String,
        /// Keep the last N entries (a thread keeps its opening message).
        #[arg(short = 'n', long = "tail", visible_alias = "last", value_name = "N")]
        tail: Option<usize>,
        /// Print new entries as they land.
        #[arg(short = 'f', long, conflicts_with = "all")]
        follow: bool,
        /// Include all retained history, including prior sessions.
        #[arg(long)]
        all: bool,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show token usage and cost for each turn in an agent session.
    History {
        /// Agent whose turns to show: @handle, @handle#lane, pet name, or pane id (tmux:%12).
        reference: String,
        /// Keep the last N rows (turns with --json).
        #[arg(short = 'n', long = "tail")]
        tail: Option<usize>,
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Credit the agents and models that worked a lane.
    Attribution {
        /// Scope to one lane: `#channel`, worktree, path, or directory name.
        #[arg(
            value_name = "SCOPE",
            conflicts_with = "all",
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::scope_names)
        )]
        scope: Option<String>,
        /// Scope to one branch; defaults to the selected checkout's HEAD, none with `--all`.
        #[arg(long, value_name = "BRANCH")]
        branch: Option<String>,
        /// Include every lane, not just the current channel.
        #[arg(long)]
        all: bool,
        /// Emit JSON.
        #[arg(long, conflicts_with = "md")]
        json: bool,
        /// Emit a markdown block for a pull-request body.
        #[arg(long)]
        md: bool,
    },
    /// Show live agent resource usage.
    Top(TopArgs),
    /// Focus an agent pane.
    Focus {
        /// Agent to focus: @handle, @handle#lane, pet name, or pane id (tmux:%12).
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::agent_refs
        ))]
        reference: String,
    },
    /// Fork an agent with its full conversation history under a new session id.
    Fork(ForkArgs),
    /// Move yourself into a fresh session in a new tab (agent-only).
    #[command(
        long_about = "Run only inside an agent. Move into a fresh session in a new, unfocused tab with NOTE as its first prompt. Molting does not count toward max-chain-length. The old session closes when its turn ends, or after --when-idle; typing into it keeps it."
    )]
    Molt(MoltArgs),
    /// Wait for supervised runs or interactive agents; several references join.
    ///
    /// An agent joining only runs it launched that report to it is not held: the join returns at
    /// once with a report row (status, elapsed, response file) for each settled run and a
    /// still-running line for each other, exiting 75 while any runs, and the answers arrive in
    /// its AGENT_REPORT or SUBAGENT_REPORT. There `--timeout` has no effect and `--stream` is
    /// refused. Any other join blocks and prints the answers.
    Wait {
        /// Agents or runs to wait for: @handle, @handle#lane, pet name, pane id (tmux:%12), or
        /// run id; `-` reads one address per line from stdin.
        #[arg(
            required_unless_present = "filters",
            num_args = 1..,
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::agent_refs)
        )]
        references: Vec<String>,
        /// Select the agents to wait for with `field=value` terms, as `agents list --filter`
        /// reads them; repeatable, `--filter help` lists fields.
        #[arg(
            long = "filter",
            value_name = "QUERY",
            add = clap_complete::ArgValueCompleter::new(crate::cli::complete::filter_terms)
        )]
        filters: Vec<String>,
        /// Wait for every agent `--filter` or stdin selects.
        #[arg(long)]
        all: bool,
        /// Return when the first target finishes; print its result block, or a one-entry map with
        /// `--json`.
        #[arg(long, conflicts_with = "stream")]
        any: bool,
        /// Stop waiting after this duration.
        #[arg(long, value_parser = crate::cli::supervised::parse_timeout)]
        timeout: Option<Duration>,
        /// Tail the transcript while waiting.
        #[arg(long)]
        stream: bool,
        /// Replay the transcript from the top before tailing.
        #[arg(long, requires = "stream")]
        from_start: bool,
        /// Emit a labeled result map for joins; with `--stream`, emit NDJSON run events.
        #[arg(long)]
        json: bool,
    },
    /// Stop a supervised run or close an agent pane.
    Stop {
        /// Agent or run to stop: @handle, @handle#lane, pet name, pane id (tmux:%12), or run
        /// id; `-` reads one address per line from stdin.
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::agent_refs
        ))]
        reference: Option<String>,
        /// Select the agents to stop with `field=value` terms, as `agents list --filter`
        /// reads them; repeatable, `--filter help` lists fields.
        #[arg(
            long = "filter",
            value_name = "QUERY",
            add = clap_complete::ArgValueCompleter::new(crate::cli::complete::filter_terms)
        )]
        filters: Vec<String>,
        /// Stop every agent the address, `--filter`, or stdin selects.
        #[arg(long)]
        all: bool,
        /// Stop the agent once it has rested this long with nothing owed
        /// (`3m` when bare); a prompt from the user withdraws the request, as does `off`.
        #[arg(
            long,
            value_name = "DURATION|off",
            num_args = 0..=1,
            default_missing_value = stop::WHEN_IDLE_DEFAULT,
            value_parser = parse_when_idle,
            conflicts_with_all = ["all", "filters"]
        )]
        when_idle: Option<WhenIdle>,
    },
    /// Stop an agent and relaunch it in place, resuming its session; an agent stopped mid-turn
    /// gets one continue.
    Restart {
        /// Agent to restart: @handle, @handle#lane, pet name, or pane id (tmux:%12);
        /// `-` reads one address per line from stdin.
        #[arg(add = clap_complete::ArgValueCandidates::new(
            crate::cli::complete::agent_refs
        ))]
        reference: Option<String>,
        /// Select the agents to restart with `field=value` terms, as `agents list --filter`
        /// reads them; repeatable, `--filter help` lists fields.
        #[arg(
            long = "filter",
            value_name = "QUERY",
            add = clap_complete::ArgValueCompleter::new(crate::cli::complete::filter_terms)
        )]
        filters: Vec<String>,
        /// Restart every agent the address, `--filter`, or stdin selects.
        #[arg(long)]
        all: bool,
        /// Run this agent on another account of its provider; the room's selection is unchanged.
        #[arg(long, value_name = "NAME")]
        account: Option<rimz::ids::LoginName>,
        /// Reopen the agent at rest: no continue for a turn it stopped mid-way, nor a
        /// team leader's with no stage open.
        #[arg(long)]
        no_continue: bool,
    },
    /// Compact an agent's context at its next turn boundary, or now with `--hard`.
    Compact {
        /// Agent to compact: @handle, @handle#lane, pet name, or pane id (tmux:%12).
        #[arg(add = clap_complete::ArgValueCandidates::new(crate::cli::complete::agent_refs))]
        reference: String,
        /// Replace the configured compaction brief; an empty string sends the bare command.
        instruction: Option<String>,
        /// Send no continue after compacting yourself mid-turn.
        #[arg(long)]
        no_continue: bool,
        /// Compact a busy agent now: end its turn for the compaction and continue it afterward.
        #[arg(long, conflicts_with = "no_continue")]
        hard: bool,
    },
    /// Resume a closed agent or a lane's closed agents where they left off.
    Resume {
        /// Lane: `#channel`, worktree, branch, or directory;
        /// `@handle` or a session id for one closed session.
        #[arg(
            value_name = "SCOPE",
            conflicts_with = "worktree",
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::scope_names)
        )]
        scope: Option<String>,
        /// Filter to one lane by worktree name or path (flag spelling of SCOPE).
        #[arg(
            long,
            short = 'w',
            value_name = "NAME",
            add = clap_complete::ArgValueCandidates::new(crate::cli::complete::worktrees)
        )]
        worktree: Option<String>,
        /// Start new sessions in the lane's saved shape.
        #[arg(long)]
        fresh: bool,
        /// Open without focusing the resumed tab.
        #[arg(long)]
        bg: bool,
        /// Reopen one session on another account of its provider; the room's selection is
        /// unchanged (@handle only).
        #[arg(long, value_name = "NAME")]
        account: Option<rimz::ids::LoginName>,
        #[command(flatten)]
        overrides: SessionResumeOverrides,
    },
    /// Force-refresh agent-card context from local transcripts and helpers.
    Refresh(RefreshArgs),
    /// Inspect or change one agent's keep-warm, compaction, or dollar cap.
    Tune(TuneArgs),
    /// Inspect or change one agent's dollar cap (compatibility alias).
    #[command(hide = true)]
    Budget(BudgetArgs),
    /// Hidden wrapper used inside launched agent panes.
    #[command(hide = true)]
    Exec(Box<ExecArgs>),
    #[command(hide = true)]
    SessionStep(session_step::Args),
    #[command(hide = true)]
    RunCommand(run_command::Args),
    /// Hidden helper the producer spawns to nudge a parked agent when its resume
    /// condition is due (`sidebar::enrich` auto-continue).
    #[command(hide = true)]
    AutoContinue(HelperRequestArgs<AutoContinueRequest>),
    /// Hidden helper the producer spawns to compact an eligible idle agent
    /// before its provider prompt cache expires.
    #[command(hide = true)]
    IdleCompact(HelperRequestArgs<IdleCompactRequest>),
    #[command(hide = true)]
    CeilingCompact(HelperRequestArgs<rimz::harness::soft_compact::CeilingCompactRequest>),
    /// Hidden helper the producer spawns to stop an agent whose
    /// `stop --when-idle` request is due.
    #[command(hide = true)]
    IdleStop(HelperRequestArgs<rimz::harness::idle_stop::IdleStopHelperRequest>),
    /// Hidden helper a replaced session's turn-end hook spawns to close it once it has rested
    /// the time its molt booked.
    #[command(hide = true)]
    MoltClose(HelperRequestArgs<rimz::launcher::molt::MoltCloseRequest>),
    /// Hibernate a resting agent to free memory (freeze where swap admits, else unload).
    Hibernate(hibernate::HibernateArgs),
    /// Hidden helper that thaws a hibernating pane.
    #[command(hide = true)]
    Wake(HelperRequestArgs<rimz::harness::hibernate::WakeHelperRequest>),
    /// Hidden helper that samples refault counters after a thaw.
    #[command(hide = true)]
    WakeRefault(HelperRequestArgs<rimz::harness::hibernate::RefaultHelperRequest>),
    /// Hidden helper that refreshes a sleeping agent's prompt cache.
    #[command(hide = true)]
    CacheKeepalive(HelperRequestArgs<rimz::harness::cache_keepalive::CacheKeepaliveRequest>),
    /// Hidden helper the producer spawns to redeem an account-wide reset
    /// credit (Codex or Claude) after rechecking current provider state.
    #[command(hide = true)]
    AutoRedeem(HelperRequestArgs<AutoRedeemRequest>),
    /// Hidden helper that interrupts an agent after its dollar cap is crossed.
    #[command(hide = true)]
    BudgetPark(HelperRequestArgs<BudgetParkRequest>),
    /// Hidden helper that tells a parent its child stopped on a provider limit.
    #[command(hide = true)]
    ParkNotice(HelperRequestArgs<rimz::harness::park_notice::ParkNoticeRequest>),
    /// Hidden helper that interrupts a mid-turn stalled agent once per turn.
    #[command(hide = true)]
    StallInterrupt(HelperRequestArgs<rimz::harness::stall_interrupt::StallInterruptRequest>),
    /// Hidden helper that presses once-allow on a due `auto-approve` permission ask.
    #[command(hide = true)]
    AutoApprove(HelperRequestArgs<rimz::harness::auto_approve::AutoApproveRequest>),
    /// Hidden helper that tells a parent its child went silent past the stall window.
    #[command(hide = true)]
    StallNotice(HelperRequestArgs<rimz::harness::stall_notice::StallNoticeRequest>),
    /// Hidden helper that nudges a resting unfinished team once per stage visit.
    #[command(hide = true)]
    StallNudge(HelperRequestArgs<rimz::harness::stall_nudge::StallNudgeRequest>),
    /// Hidden helper that settles a supervised run after its durable deadline.
    #[command(hide = true)]
    RunTimeout(HelperRequestArgs<RunTimeoutRequest>),
    /// Hidden helper that stops a launch past its call's `timeout`.
    #[command(hide = true)]
    CallTimeout(HelperRequestArgs<CallTimeoutRequest>),
    /// Hidden helper that records and repairs a subagent whose parent ended.
    #[command(hide = true)]
    OrphanSubagent(HelperRequestArgs<OrphanSubagentRequest>),
    /// Hidden helper that reconstructs a missed subagent fleet digest.
    #[command(hide = true)]
    SubagentDigest(HelperRequestArgs<SubagentDigestRequest>),
    /// Hidden helper for the parked wrapper's store-owning duties.
    #[command(hide = true)]
    SuperviseDuty(HelperRequestArgs<exec::SuperviseDutyRequest>),
    /// Hidden helper the producer spawns to refresh one provider's account usage
    /// (rate-limit windows + paid credits) into the shared cache.
    #[command(hide = true)]
    RefreshUsage(HelperRequestArgs<AccountUsageRefreshRequest>),
    /// Hidden helper an installed hook spawns to refresh one session's context
    /// sidecar from its provider's out-of-band source.
    #[command(hide = true)]
    RefreshContext(HelperRequestArgs<LifecycleRefreshRequest>),
    /// Hidden host-side relay child spawned by `rimz agents exec` for requests
    /// arriving on `RIMZ_HOST_RELAY`.
    #[command(hide = true)]
    HostRelay(host_relay::HostRelayArgs),
}

fn parse_helper_request<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, String> {
    serde_json::from_str(value).map_err(|err| err.to_string())
}

#[derive(Debug, Args)]
struct HelperRequestArgs<T>
where
    T: Clone + Send + Sync + serde::de::DeserializeOwned + 'static,
{
    #[arg(
        long,
        hide = true,
        value_name = "JSON",
        value_parser = parse_helper_request::<T>
    )]
    request: T,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct SubagentDigestRequest {
    workspace_id: rimz::WorkspaceId,
    parent_agent_id: AgentSessionId,
}

#[derive(Debug, Args)]
struct ExecArgs {
    kind: String,
    #[arg(long)]
    worktree_path: Option<PathBuf>,
    #[arg(
        long,
        hide = true,
        value_name = "PATH",
        required_unless_present_any = ["request", "hold_unloaded"],
        conflicts_with_all = ["request", "hold_unloaded"]
    )]
    request_file: Option<PathBuf>,
    // A wrapper started by a pre-request-file binary must still park under the new one.
    // Remove this legacy flag in the following release.
    #[arg(
        long,
        hide = true,
        value_name = "JSON",
        required_unless_present_any = ["request_file", "hold_unloaded"],
        conflicts_with = "hold_unloaded"
    )]
    request: Option<String>,
    #[arg(long, hide = true)]
    supervise: Option<PathBuf>,
    /// Start the wrapper directly in the providerless unloaded hold for a named session.
    #[arg(long, hide = true, value_name = "PATH")]
    hold_unloaded: Option<PathBuf>,
    /// Inherited control socket fd handed across same-PID exec into `--hold-unloaded`.
    #[arg(long, hide = true, value_name = "FD", requires = "hold_unloaded")]
    control_sock_fd: Option<i32>,
}

pub fn run(args: AgentsArgs, globals: &GlobalFlags) -> Result<()> {
    let AgentsArgs {
        command,
        launch,
        all,
        json,
    } = args;
    match command {
        Some(AgentsSubcmd::Mark(args)) => return mark::run(args, globals),
        Some(AgentsSubcmd::Validate { json }) => return validate::run(json),
        Some(AgentsSubcmd::Launch(launch)) => {
            // The required `launch-spec` Clap group guarantees an explicit launch spec.
            let spec = launch
                .spec
                .as_deref()
                .expect("required launch-spec group guarantees a spec");
            match top_level_spec_route(spec) {
                TopLevelSpecRoute::Scope => return Err(scope_refusal(spec, false).into()),
                TopLevelSpecRoute::Address => {
                    return Err(UsageError::new(format!(
                        "`{spec}` is an agent address, not a launch spec; try `rimz agents show {spec}` or `rimz message {spec} \"…\"`"
                    ))
                    .into());
                }
                TopLevelSpecRoute::Launch => {}
            }
            return dispatch_launch(*launch, false, globals, false);
        }
        Some(AgentsSubcmd::Explain(args)) => return explain::run(args, globals),
        Some(AgentsSubcmd::Check(args)) => return run_check(args),
        Some(AgentsSubcmd::Register(args)) => return run_register(args),
        Some(AgentsSubcmd::Profiles { json, path, teams }) => {
            let (config, sources) = rimz::config::MachineConfig::load_with_agent_spec_sources()
                .context("loading machine config")?;
            crate::cli::report_definition_errors(&config)?;
            let mut reports = crate::cli::profile_report::available_profiles(
                &config.agents.profiles,
                &config.agents.commands,
                &sources,
                rimz::config::effective::ProfileScope::Agents,
            );
            let mut team_profiles_hidden = false;
            if !teams {
                let (team, standalone) = crate::cli::profile_report::partition_team_profiles(
                    reports,
                    &config.agents.teams,
                );
                team_profiles_hidden = !team.is_empty();
                reports = standalone;
            }
            return crate::cli::profile_report::list_profiles(
                reports,
                crate::cli::profile_report::ProfileListing::Agents {
                    team_profiles_hidden,
                },
                json,
                path,
            );
        }
        Some(AgentsSubcmd::Exec(exec)) => return run_exec(*exec, globals),
        Some(AgentsSubcmd::SessionStep(args)) => return session_step::run(args),
        Some(AgentsSubcmd::RunCommand(args)) => return run_command::run(args, globals),
        Some(AgentsSubcmd::AutoContinue(args)) => return run_auto_continue(args.request),
        Some(AgentsSubcmd::IdleCompact(args)) => return run_idle_compact(args.request),
        Some(AgentsSubcmd::CeilingCompact(args)) => return ceiling_compact::run(args.request),
        Some(AgentsSubcmd::IdleStop(args)) => return run_idle_stop(args.request, globals),
        Some(AgentsSubcmd::MoltClose(args)) => return molt::run_molt_close(args.request),
        Some(AgentsSubcmd::Hibernate(args)) => return hibernate::dispatch(args, globals),
        Some(AgentsSubcmd::Wake(args)) => return hibernate::wake(args.request),
        Some(AgentsSubcmd::WakeRefault(args)) => {
            rimz::harness::hibernate::sample_wake_refault(args.request);
            return Ok(());
        }
        Some(AgentsSubcmd::CacheKeepalive(args)) => return cache_keepalive::run(args.request),
        Some(AgentsSubcmd::AutoRedeem(args)) => return run_auto_redeem(args.request),
        Some(AgentsSubcmd::BudgetPark(args)) => return run_budget_park(args.request),
        Some(AgentsSubcmd::ParkNotice(args)) => return park_notice::run(args.request, globals),
        Some(AgentsSubcmd::StallInterrupt(args)) => return stall_interrupt::run(args.request),
        Some(AgentsSubcmd::AutoApprove(args)) => return auto_approve::run(args.request),
        Some(AgentsSubcmd::StallNotice(args)) => return stall_notice::run(args.request),
        Some(AgentsSubcmd::StallNudge(args)) => return stall_nudge::run(args.request),
        Some(AgentsSubcmd::RunTimeout(args)) => return run_timeout(args.request, globals),
        Some(AgentsSubcmd::CallTimeout(args)) => return call_timeout(args.request, globals),
        Some(AgentsSubcmd::OrphanSubagent(args)) => {
            return repair_orphan(args.request, globals);
        }
        Some(AgentsSubcmd::SubagentDigest(args)) => {
            return subagent_report::backstop_digest(args.request);
        }
        Some(AgentsSubcmd::SuperviseDuty(args)) => return exec::run_supervise_duty(args.request),
        Some(AgentsSubcmd::RefreshUsage(args)) => return run_refresh_usage(args.request),
        Some(AgentsSubcmd::RefreshContext(args)) => return refresh_context::run(args.request),
        Some(AgentsSubcmd::HostRelay(args)) => return host_relay::run(args),
        Some(AgentsSubcmd::Tune(args)) => return run_tune(args, globals),
        Some(AgentsSubcmd::Budget(args)) => return run_tune(args.into(), globals),
        Some(AgentsSubcmd::List {
            scope,
            json,
            all,
            worktree,
            filters,
            quiet,
        }) => return list_agents(json, quiet, all, scope.or(worktree), &filters, globals),
        Some(AgentsSubcmd::Show {
            reference,
            json,
            capture,
            ansi,
        }) => {
            return show_agent(reference, json, capture, ansi, globals);
        }
        Some(AgentsSubcmd::Logs {
            reference,
            tail,
            follow,
            all,
            json,
        }) => return logs_agent(reference, tail, follow, all, json, globals),
        Some(AgentsSubcmd::History {
            reference,
            tail,
            json,
        }) => return history_agent(reference, tail, json, globals),
        Some(AgentsSubcmd::Attribution {
            scope,
            branch,
            all,
            json,
            md,
        }) => return attribution(scope, branch, all, json, md, globals),
        Some(AgentsSubcmd::Top(args)) => return run_top(args, globals),
        Some(AgentsSubcmd::Focus { reference }) => return focus_agent(reference, globals),
        Some(AgentsSubcmd::Fork(args)) => return run_fork(args, globals),
        Some(AgentsSubcmd::Molt(args)) => return run_molt(args, globals),
        Some(AgentsSubcmd::Wait {
            references,
            filters,
            all,
            any,
            timeout,
            stream,
            from_start,
            json,
        }) => {
            let Some(references) = wait_references(references, &filters, all, globals)? else {
                return Ok(());
            };
            let references = references
                .into_iter()
                .map(|reference| (reference.clone(), reference))
                .collect();
            return wait_agent(references, any, timeout, stream, from_start, json, globals);
        }
        Some(AgentsSubcmd::Stop {
            reference,
            filters,
            all,
            when_idle,
        }) => return stop_agent(reference, filters, all, when_idle, globals),
        Some(AgentsSubcmd::Restart {
            reference,
            filters,
            all,
            account,
            no_continue,
        }) => return restart_agent(reference, filters, all, account, no_continue, globals),
        Some(AgentsSubcmd::Compact {
            reference,
            instruction,
            no_continue,
            hard,
        }) => {
            return compact::compact_agent(reference, instruction, no_continue, hard, globals);
        }
        Some(AgentsSubcmd::Resume {
            scope,
            worktree,
            bg,
            fresh,
            account,
            overrides,
        }) => {
            if let Some(reference) = scope.as_deref().filter(|scope| scope.starts_with('@')) {
                if fresh {
                    return Err(UsageError::new(
                        "--fresh takes a lane scope, not an agent reference; drop --fresh to resume this session".to_owned(),
                    ).into());
                }
                return resume::resume_agent(reference, bg, account, overrides, globals);
            }
            if account.is_some() {
                return Err(UsageError::new(
                    "--account applies to one closed session (`rimz agents resume @<ref> --account <name>`) or a single-provider cohort (`rimz agents <spec> --continue --account <name>`)".to_owned(),
                ).into());
            }
            if overrides != SessionResumeOverrides::default() {
                return Err(UsageError::new(
                    "launch overrides apply to one closed session (@handle or @<session-id>); to change a lane's settings use rimz agents <spec> --continue or rimz teams resume".to_owned(),
                ).into());
            }
            return resume_lane(scope.or(worktree), bg, fresh, globals);
        }
        Some(AgentsSubcmd::Refresh(args)) => return run_refresh(args, globals),
        None => {}
    }
    if let Some(refusal) = launch_refusal(&launch, all, json) {
        return Err(refusal.into());
    }
    if let Some(spec) = launch.spec.as_deref()
        && top_level_spec_route(spec) == TopLevelSpecRoute::Address
    {
        return Err(UsageError::new(format!(
            "`{spec}` is an agent address, not a launch spec; try `rimz agents show {spec}`, `rimz message {spec} \"…\"`, or `rimz agents list`"
        ))
        .into());
    }
    dispatch_launch(launch, json, globals, true)
}

fn dispatch_launch(
    launch: AgentLaunchArgs,
    json: bool,
    globals: &GlobalFlags,
    bare: bool,
) -> Result<()> {
    let mut args = AgentsArgs {
        command: None,
        launch,
        all: false,
        json,
    };
    let fire = rimz::harness::loop_task::read_fire_env();
    let history_origin = Some(rimz::launch_history::origin_from_env());
    append_fire_trigger(&mut args.launch, fire.as_ref());
    validate_report(&args.launch)?;
    if args.launch.print || args.launch.stay == Some(rimz::harness::block::Stay::TurnEnd) {
        let one_task_flag = if args.launch.print {
            "`--schema`"
        } else {
            "`--stay false`"
        };
        let (mut request, presentation) = match into_supervised_request(args) {
            Ok(built) => built,
            Err(err)
                if err
                    .downcast_ref::<rimz::harness::seat::SeatRequestError>()
                    .is_some() =>
            {
                exit_print_usage_error(in_flag_terms(err, one_task_flag))
            }
            Err(err) => return Err(err),
        };
        stamp_fire(&mut request, fire);
        return match run_print(request, presentation, history_origin, globals) {
            Ok(Some(exit_code)) => std::process::exit(exit_code),
            Ok(None) => Ok(()),
            Err(err)
                if err.downcast_ref::<crate::cli::ExitCodeError>().is_some()
                    || rimz::launcher::is_launch_refusal_error(&err) =>
            {
                Err(err)
            }
            Err(err) => exit_print_usage_error(in_flag_terms(err, one_task_flag)),
        };
    }
    if json {
        bail!(
            "--json is only supported with `rimz agents list`; on `-p`, choose output with `--output-format json`"
        );
    }
    let one_seat_flag = match (&args.launch.stay, &args.launch.schema) {
        (Some(rimz::harness::block::Stay::Rest(_)), _) => "`--stay`",
        (_, Some(_)) => "`--schema`",
        _ => "`--timeout`",
    };
    launch_layout(args, globals, true, fire, history_origin).map_err(|error| {
        crate::cli::render::launch_suggestions::agents_error(
            in_flag_terms(error, one_seat_flag),
            bare,
        )
    })
}

/// A launch's refusal of the one agent seat a call option needs, worded for `flag`, the option
/// that asked for it; any other error passes as it is.
fn in_flag_terms(error: anyhow::Error, flag: &str) -> anyhow::Error {
    use rimz::harness::call::SeatRefusal;
    let Some(refusal) = error.downcast_ref::<SeatRefusal>() else {
        return error;
    };
    anyhow::anyhow!(match refusal {
        SeatRefusal::Layout { spec } => {
            format!("`{spec}` is a layout of several seats; {flag} launches one agent")
        }
        SeatRefusal::NoAgent { spec } => format!("`{spec}` runs no agent; {flag} needs one"),
        SeatRefusal::Team { spec } => format!("`{spec}` is a team; {flag} launches one agent"),
        SeatRefusal::NotAgentProfile { spec } => format!(
            "`{spec}` is not an agent profile, and {flag} launches one; `rimz agents profiles` \
             lists the launchable profiles"
        ),
        SeatRefusal::TeamSeat { spec, team } => format!(
            "`{spec}` is a seat of team `{team}`; with {flag} it runs one agent outside any team, \
             so launch it without {flag} or launch the team with `rimz teams`"
        ),
    })
}

/// A launch made under a loop fire gets what fired it appended to a nonblank prompt; it
/// launches as it does from a shell otherwise.
fn append_fire_trigger(
    launch: &mut AgentLaunchArgs,
    fire: Option<&rimz::harness::loop_task::FireEnv>,
) {
    if let Some(trigger) = fire.and_then(|fire| fire.trigger.as_deref())
        && let Some(prompt) = launch
            .prompt_mut()
            .filter(|prompt| !prompt.trim().is_empty())
    {
        prompt.push_str("\n\n");
        prompt.push_str(trigger);
    }
}

/// Stamp a supervised launch made under a loop fire with that fire: its run and its agent
/// carry the fire id, the task's name at the fire and the fire's booking chain.
fn stamp_fire(
    request: &mut rimz::harness::run::SupervisedRunRequest,
    fire: Option<rimz::harness::loop_task::FireEnv>,
) {
    let Some(fire) = fire else {
        return;
    };
    request.loop_fire = Some(fire.fire);
    request.loop_task = Some(fire.task).filter(|task| !task.is_empty());
    request.loop_booked_by = fire.booked_by;
    request.loop_on = fire.on;
    request.loop_booked_tier = fire.booked_tier;
}

/// `--report` asks for or drops the report a launch task produces; refuse it where no such task
/// exists. Only a written `-p` makes a print run: a launch under a loop fire is the launch it
/// types.
fn validate_report(launch: &AgentLaunchArgs) -> Result<()> {
    if launch.cohort.report.is_none() {
        return Ok(());
    }
    if launch.cohort.continue_cohort {
        bail!(
            "--report cannot be combined with --continue: a resumed cohort has no launch task to report on; drop --report"
        );
    }
    if launch.print {
        bail!(
            "--report cannot be combined with `-p`: a foreground print run prints its answer inline; use `--stay false` instead of `-p`, or drop --report"
        );
    }
    if !launch.prompted() {
        bail!(
            "--report requires a prompt: without a launch task there is nothing to report on; add a prompt, or drop --report"
        );
    }
    Ok(())
}

/// The call `--stay`, `--schema`, and `--timeout` ask of a launch beyond opening it; none when
/// they ask nothing. Refuses, as usage errors, the retired `-p --bg`, a one-task run's flag on a
/// launch that starts no such run, a `--stay false` or `--schema` with no prompt, and a schema
/// that cannot be read or parsed as a type string.
fn call_options(launch: &AgentLaunchArgs) -> Result<Option<rimz::harness::call::CallSpec>> {
    use rimz::harness::block::Stay;
    let usage = |text: &str| -> anyhow::Error { UsageError::new(text.to_owned()).into() };
    if launch.print && launch.cohort.bg && !launch.subagent {
        return Err(usage(
            "`-p --bg` is retired: `--stay false` starts the run that closes once a turn ends \
             with nothing owed",
        ));
    }
    let stay = launch.stay.unwrap_or_default();
    let one_task = launch.print || stay == Stay::TurnEnd;
    if launch.keep && !one_task {
        return Err(usage(
            "--keep leaves a run's pane open after it ends; add `-p` or `--stay false`",
        ));
    }
    let one_task_flags = [
        (launch.stdin, "--stdin reads the prompt of"),
        (
            launch.input_format.is_some(),
            "--input-format reads the prompt of",
        ),
        (launch.max_turns.is_some(), "--max-turns caps"),
    ];
    if !one_task && let Some((_, flag)) = one_task_flags.into_iter().find(|(set, _)| *set) {
        return Err(usage(&format!(
            "{flag} a run that closes once a turn ends with nothing owed; add `-p` or `--stay \
             false`"
        )));
    }
    let prompted = launch.prompted();
    if stay == Stay::TurnEnd && !prompted {
        return Err(usage(
            "--stay false needs a prompt: the run it starts closes once a turn ends with nothing \
             owed",
        ));
    }
    let schema = launch.schema.as_deref().map(answer_schema).transpose()?;
    if schema.is_some() && !prompted {
        return Err(usage(
            "--schema needs a prompt: the answer it asks for is the prompt's",
        ));
    }
    if stay == Stay::UntilStopped && schema.is_none() && launch.timeout.is_none() {
        return Ok(None);
    }
    Ok(Some(rimz::harness::call::CallSpec {
        stay,
        schema,
        timeout: launch.timeout,
    }))
}

/// Resolve `--schema`: a path whose metadata reads as a non-directory file (mapped from a sandbox
/// caller when set) is read with trailing whitespace trimmed before parsing; anything else parses
/// inline as a type string.
fn answer_schema(raw: &str) -> Result<rimz::harness::block::Schema> {
    let host = rimz::sandbox::map_caller_path(Path::new(raw));
    if std::fs::metadata(&host).is_ok_and(|meta| !meta.is_dir()) {
        let contents = std::fs::read_to_string(&host).map_err(|error| {
            UsageError::new(format!("--schema `{raw}` cannot be read: {error}"))
        })?;
        return rimz::harness::block::Schema::parse(contents.trim_end())
            .map_err(|error| UsageError::new(format!("--schema `{raw}`: {error}")).into());
    }
    rimz::harness::block::Schema::parse(raw).map_err(|error| {
        UsageError::new(format!(
            "--schema `{raw}` is neither a file nor a valid type: {error}"
        ))
        .into()
    })
}

/// `rimz loop add --agent`'s check: refuse what a fire's launch cannot carry, then resolve the
/// spec the way the launch resolves it, and describe the launch for the add's receipt.
pub(super) fn check_loop_launch(
    args: &AgentsArgs,
    place: &crate::cli::loop_launch::LoopLaunchPlace<'_>,
) -> Result<crate::cli::loop_launch::LoopLaunch> {
    if args.command.is_some() || !args.is_launch() {
        bail!("the target reads as a `rimz agents` verb or address, not a launch spec");
    }
    let launch = &args.launch;
    let refusals = [
        (
            launch.cohort.report.is_some(),
            "--report is not used in a loop task: a fire's launch always reports to its booker",
        ),
        (launch.stdin, "--stdin reads a fire's stdin, which is empty"),
        (
            launch.input_format == Some(InputFormat::StreamJson),
            "--input-format stream-json reads a fire's stdin, which is empty",
        ),
        (
            matches!(launch.resume, Some(None)),
            "a bare --resume opens a picker no fire can answer; give the session id",
        ),
    ];
    if let Some((_, refusal)) = refusals.into_iter().find(|(set, _)| *set) {
        bail!("{refusal}; remove it from the tail");
    }
    call_options(launch)?;
    if launch.print {
        validate_supervised_output(args, launch.output_format.unwrap_or_default())?;
    }
    if place.each_worktree
        && let Some(flag) = cohort_place_flag(&launch.cohort)
    {
        bail!("{flag} in the tail places the launch, and --each-worktree places each fire");
    }
    let machine_config = crate::cli::machine_config();
    let effective = rimz::config::effective::load(&machine_config, place.project_root)?;
    let scope =
        rimz::config::effective::ProfileScope::for_subagent_profile(launch.subagent_profile);
    if scope == rimz::config::effective::ProfileScope::Subagents {
        rimz::harness::plan::check_subagent_profile_spec(
            &effective,
            &machine_config.agents.commands,
            launch.spec.as_deref(),
            rimz::harness::plan::EmbeddedAdmission::None,
        )?;
    }
    // The lane a fire launches into, as the launch reads it; a fire's own worktree is not
    // known yet, so only the tail's `--channel` names one there.
    let lane = launch
        .cohort
        .channel
        .as_deref()
        .map(rimz::ids::LaneName::dashed)
        .or_else(|| {
            (!place.each_worktree).then(|| {
                rimz::harness::lanes::directory_channel(place.project_root, place.project_root)
            })?
        });
    let snapshot = match &lane {
        Some(_) if launch.spec.is_some() => {
            let workspace = rimz::WorkspaceResolver::resolve_participant(
                place.project_root,
                Some(place.project_root.to_path_buf()),
            )?;
            crate::cli::open_existing_store(&workspace)?
                .map(|store| store.snapshot_cached())
                .transpose()
                .context("reading agent snapshot")?
        }
        _ => None,
    };
    // A resume tail (`--continue`, `--resume`) strips harness and tier at cohort matching, so
    // probe it the same way; still refuse an explicit incompatible `--harness` + `--model` pair
    // at booking before stripping, while fresh tails enforce the full harness-needs-model rule.
    let mut overrides = launch_resolve::typed_overrides(&launch.overrides)?;
    if launch.cohort.continue_cohort || launch.resume.is_some() {
        if let (Some(harness), Some(model)) = (overrides.harness, overrides.preset.model.as_deref())
        {
            rimz::config::HarnessRefusal::check_model(harness, model, machine_config.models())?;
        }
        overrides.harness = None;
        overrides.tier = None;
    }
    // A tier route can fall back to another kind at any fire, so the kinds are every one the
    // route reaches, not the first a room-less resolve picks.
    let kinds = rimz::launcher::resolve::routable_kinds(
        snapshot.as_ref(),
        &machine_config,
        &effective,
        scope,
        launch.spec.as_deref(),
        launch.prompt(),
        &overrides,
        launch.cohort.budget,
        launch.max_turns,
        lane.as_ref().filter(|_| !launch.subagent_profile),
        launch.name.is_some(),
        rimz::harness::plan::EmbeddedAdmission::None,
    )?;
    Ok(crate::cli::loop_launch::LoopLaunch {
        worktree: launch.cohort.worktree.clone(),
        prompt: launch
            .prompt()
            .is_some_and(|prompt| !prompt.trim().is_empty()),
        print: launch.print,
        stay: launch.stay.unwrap_or_default(),
        timeout: launch.timeout,
        account: launch.overrides.account.clone(),
        kinds,
        resumes_session: matches!(launch.resume, Some(Some(_))),
        ..Default::default()
    })
}

/// The tail flag that places a cohort launch itself, which `--each-worktree` refuses.
pub(super) fn cohort_place_flag(cohort: &CohortLaunchArgs) -> Option<&'static str> {
    [
        (cohort.worktree.is_some(), "-w"),
        (cohort.channel.is_some(), "--channel"),
    ]
    .into_iter()
    .find_map(|(set, flag)| set.then_some(flag))
}

pub(in crate::cli) use rimz::launcher::BackgroundLaunch;

pub(in crate::cli) enum SupervisedBackgroundOutcome {
    Launched(BackgroundLaunch),
    BudgetExceeded { reason: String },
    Aborted,
}

pub(in crate::cli) fn launch_supervised_background(
    launch: AgentLaunchArgs,
    globals: &GlobalFlags,
) -> Result<SupervisedBackgroundOutcome> {
    let args = AgentsArgs::from_launch(launch);
    let (mut request, presentation) = into_supervised_request(args)?;
    stamp_fire(&mut request, rimz::harness::loop_task::read_fire_env());
    let Some(outcome) = run_supervised(request, presentation, None, globals, &mut None)? else {
        return Ok(SupervisedBackgroundOutcome::Aborted);
    };
    match outcome {
        SupervisedRunOutcome::Background {
            agent_name,
            run_id,
            response_path,
            report_without_recipient,
        } => Ok(SupervisedBackgroundOutcome::Launched(BackgroundLaunch {
            name: agent_name,
            run_id,
            response_path,
            report_without_recipient,
        })),
        SupervisedRunOutcome::BudgetExceeded { reason } => {
            Ok(SupervisedBackgroundOutcome::BudgetExceeded { reason })
        }
        SupervisedRunOutcome::Record(_) | SupervisedRunOutcome::DeadlinePassed(_) => {
            bail!("background supervised launch returned a blocking run record")
        }
    }
}

fn into_supervised_request(
    args: AgentsArgs,
) -> Result<(
    rimz::harness::run::SupervisedRunRequest,
    supervised::SupervisedPresentation,
)> {
    args.launch.cohort.validate_existing_worktree()?;
    if args.json && args.launch.print {
        bail!("on `-p`, choose output with `--output-format json` (`--json` is for `list`)");
    }
    if args.json {
        bail!(
            "--json is only supported with `rimz agents list`; a `--stay false` run prints its \
             agent's name on stdout"
        );
    }
    let call = if args.launch.subagent {
        None
    } else {
        call_options(&args.launch)?
    };
    let output_format = args.launch.output_format.unwrap_or_default();
    validate_supervised_output(&args, output_format)?;
    let prompt = resolve_print_prompt(&args, args.launch.input_format.unwrap_or_default())?;
    let worktree_existing_command = args
        .launch
        .cohort
        .worktree
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(|name| {
            use rimz::launcher::worktree_entry::{PrintInput, relaunch_commands};
            let input = match args.launch.input_format.unwrap_or_default() {
                InputFormat::StreamJson => PrintInput::StreamJson,
                InputFormat::Text if args.launch.stdin => PrintInput::Stdin,
                InputFormat::Text => PrintInput::Text,
            };
            relaunch_commands(
                name,
                args.launch.spec.as_deref().unwrap_or("<spec>"),
                None,
                None,
                args.launch.prompt(),
                Some(input),
                args.launch.subagent_profile,
                None,
            )
            .1
        });
    let permission_mode = interactive_permission_mode_from_flags(
        args.launch.overrides.ask,
        args.launch.overrides.auto_approve,
        args.launch.overrides.yolo,
    )?;
    let system_prompt_file = resolve_launch_prompt_file(
        args.launch.overrides.system_prompt_file.as_deref(),
        "--system-prompt-file",
    )?;
    let append_system_prompt_files =
        resolve_launch_prompt_files(&args.launch.overrides.append_system_prompt_files)?;
    let spec = args
        .launch
        .spec
        .context("supervised run requires an agent spec")?;
    let fast = args.launch.overrides.fast_override();
    let seat = rimz::harness::seat::SeatRequest::from_choices(rimz::harness::seat::SeatChoices {
        profile: Some(spec),
        harness: args.launch.overrides.harness,
        model: args.launch.overrides.model,
        tier: args.launch.overrides.tier,
        effort: args.launch.overrides.effort,
        account: args.launch.overrides.account,
        mode: permission_mode,
        isolation: args.launch.overrides.isolation,
        budget: args.launch.cohort.budget,
        // A subagent's timeout is its run's own clock; any other launch's rides its call.
        timeout: args
            .launch
            .subagent
            .then_some(args.launch.timeout)
            .flatten(),
        max_turns: args.launch.max_turns,
        fast,
    })?;
    let mut request = if args.launch.subagent {
        rimz::harness::run::SupervisedRunRequest::subagent(seat, prompt)
    } else {
        let mut request = rimz::harness::run::SupervisedRunRequest::new(
            seat,
            prompt,
            rimz::agents::ManagedLaunchState::PendingResolution,
        );
        // A `--stay false` run is the background run that closes once a turn ends with nothing
        // owed; a `-p` run closes there too, after printing its answer.
        request.background = args.launch.cohort.bg || !args.launch.print;
        request.self_cleanup_on_completion =
            request.background || args.launch.self_cleanup_on_completion;
        request.report = args.launch.cohort.report;
        request.report_to = rimz::agents::ReportTo::resolve(args.launch.cohort.report, false, true);
        request.team_seat_alone = true;
        request.call = call.map(|call| rimz::harness::call::CallSpec {
            stay: rimz::harness::block::Stay::TurnEnd,
            ..call
        });
        request
    };
    request.description = args.launch.cohort.description;
    request.worktree = args.launch.cohort.worktree;
    request.from_trunk = args.launch.from_trunk;
    request.existing = args.launch.cohort.existing;
    request.cwd = args.launch.cwd;
    request.add_dirs = args.launch.add_dirs;
    request.empty_dir = args.launch.empty_dir;
    request.channel = args.launch.cohort.channel;
    request.name = args.launch.name;
    request.subagent_profile = args.launch.subagent_profile;
    request.force_new_tab = args.launch.cohort.new_tab;
    request.system_prompt_file = system_prompt_file;
    request.append_system_prompt_files = append_system_prompt_files;
    request.warn = args.launch.warn;
    request.grace = args.launch.grace;
    request.keep = args.launch.keep;
    request.retries = args.launch.retries.unwrap_or(0);
    request.verify = args.launch.verify;
    request.max_attempts = args.launch.max_attempts;
    request.passthrough = args.launch.overrides.passthrough;
    Ok((
        request,
        supervised::SupervisedPresentation {
            output_format,
            stream_text: false,
            worktree_existing_command,
        },
    ))
}

fn validate_supervised_output(args: &AgentsArgs, output_format: OutputFormat) -> Result<()> {
    if args.launch.retries.unwrap_or(0) > 0 && output_format == OutputFormat::StreamJson {
        bail!("--retries cannot be combined with --output-format stream-json; choose text or json");
    }
    if args.launch.verify.is_some() && output_format == OutputFormat::StreamJson {
        bail!("--verify cannot be combined with --output-format stream-json; choose text or json");
    }
    if args.launch.max_attempts == Some(0) {
        bail!("--max-attempts must be at least 1");
    }
    if args.launch.max_attempts.is_some() && args.launch.verify.is_none() {
        bail!("--max-attempts requires --verify");
    }
    Ok(())
}

fn resolve_print_prompt(args: &AgentsArgs, input_format: InputFormat) -> Result<String> {
    match input_format {
        InputFormat::Text => {
            let piped = if args.launch.stdin {
                crate::cli::send::read_stdin_prompt()?
            } else {
                crate::cli::send::warn_ignored_stdin();
                None
            };
            crate::cli::send::combine_text_prompt(
                args.launch.prompt(),
                piped.as_deref(),
            )
                .ok_or_else(|| {
                    let spelling = if args.launch.print { "-p" } else { "--stay false" };
                    anyhow::anyhow!(
                        "expected a prompt for `rimz agents <spec> {spelling}` (PROMPT, `--prompt`, or `--stdin`)"
                    )
                })
        }
        InputFormat::StreamJson => {
            if args.launch.stdin {
                bail!("--input-format stream-json already reads stdin; drop --stdin");
            }
            if args.launch.prompt().is_some_and(|p| !p.trim().is_empty()) {
                bail!(
                    "--input-format stream-json reads the prompt from stdin; drop PROMPT or --prompt"
                );
            }
            let prompt = supervised::read_stream_json_prompt(std::io::stdin().lock())
                .context("reading stream-json prompt from stdin")?;
            if prompt.trim().is_empty() {
                bail!("--input-format stream-json received no user message text on stdin");
            }
            Ok(prompt)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TopLevelSpecRoute {
    Scope,
    Address,
    Launch,
}

fn top_level_spec_route(spec: &str) -> TopLevelSpecRoute {
    if spec.starts_with('#') {
        TopLevelSpecRoute::Scope
    } else if spec.starts_with('@') {
        TopLevelSpecRoute::Address
    } else {
        TopLevelSpecRoute::Launch
    }
}

/// The refusal for a no-verb `rimz agents` that names no launch spec: a
/// missing or blank SPEC, or a `#scope` in its place, whatever else was passed.
fn launch_refusal(launch: &AgentLaunchArgs, all: bool, json: bool) -> Option<UsageError> {
    match launch.spec.as_deref().map(str::trim) {
        Some(spec) if top_level_spec_route(spec) == TopLevelSpecRoute::Scope => {
            return Some(scope_refusal(spec, json));
        }
        Some(spec) if !spec.is_empty() => return None,
        _ => {}
    }
    let worktree = launch
        .cohort
        .worktree
        .as_deref()
        .filter(|name| !name.is_empty());
    let mut flags = Vec::new();
    if all {
        flags.push("--all");
    }
    if let Some(name) = worktree {
        flags.extend(["--worktree", name]);
    }
    if json {
        flags.push("--json");
    }
    Some(UsageError::missing_scene_verb(
        crate::cli::help::Scene::Agents,
        "a launch spec",
        &flags,
    ))
}

fn scope_refusal(scope: &str, json: bool) -> UsageError {
    let json = json.then_some("--json");
    let list = shell_command(["rimz", "agents", "list", scope].into_iter().chain(json));
    UsageError::new(format!(
        "`{scope}` is a scope, not a launch spec; to list that lane, run `{list}`"
    ))
}

fn exit_print_usage_error(err: anyhow::Error) -> ! {
    let mut stderr = crate::cli::render::err();
    let _ = writeln!(stderr, "rimz: {}", crate::cli::render::error_line(&err));
    let _ = crate::cli::render::write_legacy_trust_notice(&mut stderr, &err);
    std::process::exit(2);
}

impl AgentsArgs {
    /// A minimal single-agent launch for create-on-miss: the resolved kind or
    /// profile `spec`, the message as the first `prompt`, and the channel
    /// `worktree`. Everything else defaults so the launch lands where the
    /// address pointed, under the per-machine tab policy.
    fn for_create(
        spec: String,
        prompt: Option<String>,
        worktree: Option<String>,
        channel: Option<String>,
    ) -> Self {
        Self {
            launch: AgentLaunchArgs {
                spec: Some(spec),
                cohort: CohortLaunchArgs {
                    worktree,
                    channel,
                    ..Default::default()
                },
                ..Default::default()
            }
            .with_prompt(prompt),
            ..Default::default()
        }
    }
}

/// Launch a missing agent for `message --create`. A *type* handle — a kind
/// (`@codex`) or an `agents/` profile (`@planner`) — opens a fresh agent in
/// the addressed channel with the message as its first prompt; the channel names
/// (or creates) a worktree when it differs from the current one. An instance
/// handle (pet name, ordinal, session id) or a pane/`@all` address refuses,
/// because it names something that must already exist.
pub(super) fn create_on_miss(
    target: &str,
    worktree_flag: Option<&str>,
    channel_flag: Option<&str>,
    current_channel: &super::CurrentChannel,
    text: &str,
    globals: &GlobalFlags,
) -> Result<()> {
    let channel_filter = worktree_flag.or(channel_flag);
    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone())
        .context("resolving current workspace")?;
    let Some(create) = rimz::address::create_mention(
        target,
        channel_filter,
        current_channel.as_deref().map(rimz::ids::LaneName::as_str),
    )?
    else {
        bail!(
            "`{target}` cannot create an agent; address a kind or profile like `@codex` or `@planner`"
        );
    };
    let machine_config = crate::cli::machine_config();
    machine_config.require_readable_core_for_launch()?;
    let launch = rimz::config::effective::load(&machine_config, &workspace.project_root)?;
    launch.block_untrusted_reference(
        rimz::config::effective::ProfileScope::Agents,
        Some(&create.selector),
        &machine_config.agents.commands,
    )?;
    if !is_launchable_type(&create.selector, &launch.profiles) {
        launch.block_failed_reference(
            rimz::config::effective::ProfileScope::Agents,
            Some(&create.selector),
        )?;
        bail!(
            "`{target}` names a specific agent that is not running; create one with `@<kind>` or a configured profile (`rimz agents profiles`)"
        );
    }
    launch_layout(
        create_launch_args(
            create,
            target,
            worktree_flag,
            channel_flag,
            current_channel,
            text,
        ),
        globals,
        false,
        None,
        None,
    )
}

fn create_launch_args(
    create: rimz::address::CreateMention,
    target: &str,
    worktree_flag: Option<&str>,
    channel_flag: Option<&str>,
    current_channel: &super::CurrentChannel,
    text: &str,
) -> AgentsArgs {
    // `--worktree` keeps the historical worktree create-on-miss path. `--channel`
    // and inline `#name` launch into a named lane.
    let inline_named_channel = target
        .split_once('#')
        .is_some_and(|(_, channel)| rimz::ids::LaneName::is_flat(channel));
    let current_lane = current_channel.address_context().lane();
    let is_current = |channel: &str| {
        current_lane.as_ref().is_some_and(|current| {
            rimz::address::LaneSelector::parse(Some(channel)).same_lane(current)
        })
    };
    let named = channel_flag.is_some()
        || (worktree_flag.is_none() && inline_named_channel)
        || (matches!(current_channel, super::CurrentChannel::Named(_))
            && create.channel.as_deref().is_some_and(is_current));
    let (worktree, channel) = if named {
        (None, create.channel)
    } else {
        (create.channel.filter(|channel| !is_current(channel)), None)
    };
    let prompt = (!text.trim().is_empty()).then(|| text.to_owned());
    AgentsArgs::for_create(create.selector, prompt, worktree, channel)
}

/// Whether `selector` names a launchable *type* handle: a known agent kind
/// (`@codex`) or an `agents/` profile (`@planner`). A command
/// name names a raw pane, not an addressable agent, and carries no kind to
/// staff a channel — so `--create` refuses it, the same as a pet name or
/// ordinal that must already exist.
fn is_launchable_type(selector: &str, profiles: &rimz::config::ProfilesConfig) -> bool {
    rimz::agents::find_definition(selector).is_some()
        || (!selector.contains('.')
            && profiles
                .doorway()
                .into_iter()
                .any(|(name, _, _)| name == selector))
}

#[cfg(test)]
mod tests;
