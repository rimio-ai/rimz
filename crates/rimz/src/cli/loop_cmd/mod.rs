//! `rimz loop` — trigger wake-ups and command checks from schedules or signals.
//!
//! The room host keeps time while a room for the task's project is
//! open. An opt-in OS timer invokes the same scheduler for roots without one.
//! Both fire `rimz loop run <name>`, which runs an optional shell check and then
//! drives one configured prompt through either the supervised `agents -p` seam
//! or the message path to a pinned live session.
//!
//! This handler parses commands, lists room-open and next-fire state, inspects
//! run history, executes prepared supervised-run or message effects, and owns
//! terminal presentation. [`rimz::harness::schedule::runner::TaskFire`] owns the
//! hidden runner policy and its exactly-one history transition. Pure trigger
//! parsing and due evaluation live in [`rimz::harness::schedule`]; delivery mode
//! reuses the shared message seam, and ephemeral self-waits live in
//! [`rimz::harness::schedule::instances`].

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use jiff::Timestamp;

use rimz::config::{MachineConfig, TaskEntry, TaskTarget};
use rimz::disk::paths::{RuntimePaths, StatePaths};
use rimz::harness::schedule::run_control::{
    InFlightRun, RunLockInfo, RunLockState, RunLocks, in_flight_run,
};
#[cfg(test)]
use rimz::harness::schedule::run_log::CheckRecord;
use rimz::harness::schedule::run_log::{
    self, LoopRunMode, LoopRunPresentation, LoopRunRecord, LoopRunResult, ProcessExit, RunStage,
    RunTransition,
};
use rimz::harness::schedule::shell_task;
use rimz::harness::schedule::wait::WindowAccount;
use rimz::harness::schedule::{
    self, TaskAction, TaskActionKind,
    arming::{self, ArmState, Arming, DisabledReason},
    catalog::{LoadedTask, ProjectTrustMutation, TaskCatalog, TaskSource},
    strikes,
    task_record::{self, TaskRecords},
};
use rimz::harness::task_login::task_login;
use rimz::sidebar::fresh_sidebar_present;
use rimz::store::message::DeliveryGate;
use rimz::trust;
use rimz::utils::time::parse_compact_duration;
use rimz::workspace::WorkspaceResolver;

use super::GlobalFlags;
use super::render as ui;
use rimz::harness::schedule::wait::runtime_for_root;

mod add;
mod condition;
mod explain;
mod list;
mod render;
mod run_report;
#[path = "run.rs"]
mod run_tasks;
mod stop;
mod timer;
mod watch;

#[derive(Debug, Args)]
pub struct LoopArgs {
    #[command(subcommand)]
    command: LoopSubcmd,
}

#[derive(Debug, Subcommand)]
enum LoopSubcmd {
    /// Add a task, or replace the task of the same name.
    Add(Box<AddArgs>),
    /// Delete tasks by name; their run history stays.
    Remove(NamesArgs),
    /// Rename a task in the store that owns it.
    Rename(RenameArgs),
    /// Pause a task for a bounded duration.
    Pause(PauseArgs),
    /// Enable tasks here without replaying missed fires.
    Enable(ScopeArgs),
    /// Disable tasks here until explicitly enabled.
    Disable(ScopeArgs),
    /// Stop a task's active run, releasing its overlap lock.
    Stop(NameArgs),
    /// List configured tasks and whether their room is open.
    List(ListArgs),
    /// Hold a live loop dashboard open and repaint countdowns.
    Watch,
    /// Show one task's status, schedule, cause and fix, and recent history.
    Show(ShowArgs),
    /// Evaluate condition expressions without adding a task.
    Explain(ExplainArgs),
    /// Print full forensics for a task's recent runs.
    Logs(LogsArgs),
    /// Fire one task now, outside its schedule; a one-shot or subscription stays in place.
    Fire(FireArgs),
    /// Run one task now. The sidebar host calls this; humans rarely do.
    #[command(hide = true)]
    Run(RunArgs),
    /// Execute a check without inheriting its caller's controlling terminal.
    #[command(hide = true)]
    CheckExec {
        #[arg(long, allow_hyphen_values = true, required_unless_present = "argv")]
        command: Option<String>,
        /// The program and its arguments, run without a shell.
        #[arg(last = true, conflicts_with = "command")]
        argv: Vec<std::ffi::OsString>,
    },
    /// Settle the room's open fires that no process still runs. The scheduler tick calls this.
    #[command(hide = true)]
    Settle,
    /// Run one scheduler pass for roots without an open room.
    #[command(hide = true)]
    Tick,
    /// Manage the machine-wide loop timer.
    Timer(TimerArgs),
}

#[derive(Debug, Args)]
struct ListArgs {
    /// Show every known room and expand fired one-offs and wake-ups.
    #[arg(long)]
    all: bool,
    /// Print structured, uncollapsed task rows.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ExplainArgs {
    /// Condition clauses, ANDed together.
    #[arg(required = true, num_args = 1.., value_name = "EXPR")]
    expressions: Vec<String>,
    /// Print structured readings and truth.
    #[arg(long)]
    json: bool,
    /// A path in the checkout whose board and forge readings to inspect; a linked checkout reads
    /// its own, as a wait armed there does.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Provider kind for window readings.
    #[arg(long)]
    provider: Option<String>,
    /// Provider account for window readings.
    #[arg(long)]
    account: Option<rimz::ids::LoginName>,
}

#[derive(Debug, Args)]
struct TimerArgs {
    #[command(subcommand)]
    command: TimerSubcmd,
}

#[derive(Debug, Subcommand)]
enum TimerSubcmd {
    /// Install and start the one-minute user timer.
    Install,
    /// Show whether the timer is installed and active.
    Status,
    /// Stop and remove the user timer.
    Remove,
}

#[derive(Debug, Args)]
struct AddArgs {
    /// Task name (letters, digits, `-`, `_`); generated as `loop-<petname>` when omitted.
    name: Option<String>,
    /// Short description: one non-empty line, trimmed and cut past 60 characters.
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true, value_parser = super::parse_task_label)]
    label: Option<String>,
    /// Evaluate the trigger in each RimZ-owned worktree and fire there.
    #[arg(long)]
    each_worktree: bool,
    /// Run every fire in this RimZ-owned worktree, created at the first fire if missing. A
    /// launch gets it as its own `-w`; a shell command runs there.
    #[arg(long, short = 'w', value_name = "NAME")]
    worktree: Option<String>,
    /// Auto-disable after N consecutive failed fires; default 3, 0 disables.
    #[arg(long, value_name = "N")]
    max_strikes: Option<u32>,
    /// Refused: fire on a condition with `--when` instead.
    #[arg(long, value_name = "DUR")]
    until: Option<String>,
    /// Fire once: after a delay such as `30m` or `3d`, rounded up to the next minute, or at a
    /// clock time `HH:MM`, `YYYY-MM-DD HH:MM`, or `<weekday> HH:MM`.
    #[arg(long, conflicts_with = "cron")]
    at: Option<String>,
    /// Five-field cron expression (names, steps, and `@daily`-style macros accepted).
    #[arg(long, conflicts_with = "at")]
    cron: Option<String>,
    /// Fire when a state expression holds; repeated clauses are ANDed.
    #[arg(long, value_name = "EXPR", conflicts_with_all = ["at", "cron", "until"])]
    when: Vec<String>,
    /// Require the whole condition to hold continuously for this duration.
    #[arg(long = "for", value_name = "DUR", requires = "when")]
    hold: Option<String>,
    /// Keep a --when task after a fire, so it fires again; without it, it fires once.
    #[arg(long)]
    repeat: bool,
    /// Start at most one successful scheduled run per checkout; refused on a one-shot.
    #[arg(long)]
    once_per_checkout: bool,
    /// Project root whose room hosts the task; resolved to an absolute root.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Write the task to the project's `.rimz/config.toml` instead of per-machine loop.toml.
    #[arg(long)]
    project: bool,
    /// Provider whose usage windows a `window.*` condition reads; an agent task defaults to
    /// the kind its launch runs on.
    #[arg(long, value_name = "KIND")]
    provider: Option<String>,
    /// Named account whose windows the condition reads; an agent task defaults to its launch's
    /// `--account`, else the room's.
    #[arg(long, value_name = "NAME")]
    account: Option<rimz::ids::LoginName>,
    /// Busy scheduled triggers: skip (default), coalesce, queue, replace (stop for newest), or
    /// allow (agent tasks: launch beside the earlier fires' agents).
    #[arg(
        long,
        value_name = "POLICY",
        value_parser = ["skip", "coalesce", "queue", "replace", "allow"]
    )]
    overlap: Option<String>,
    /// Maximum waiting triggers with --overlap queue; default 10, at least 1.
    #[arg(long, value_name = "N")]
    overlap_limit: Option<usize>,
    /// Cap for a shell task's command; a command that outlives it fails. Default
    /// `loop.default-timeout`, else 2h. Refused beside the other kinds, which keep their own
    /// bound.
    #[arg(long, value_name = "DUR")]
    timeout: Option<String>,
    /// Each fire runs the tail as a command, word for word with no shell (the default kind).
    #[arg(long, conflicts_with_all = ["workflow", "agent", "team"])]
    shell: bool,
    /// Each fire runs `rimz workflow run <NAME>` with the tail.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["agent", "team"])]
    workflow: Option<String>,
    /// Each fire runs `rimz agents <SPEC>` with the tail.
    #[arg(long, value_name = "SPEC", conflicts_with = "team")]
    agent: Option<String>,
    /// Each fire runs `rimz teams launch <TEAM[#LANE]>` with the tail.
    #[arg(long, value_name = "TEAM[#LANE]")]
    team: Option<String>,
    /// The shell task's command (`-- sh -c '...'` for a shell), or the launch's own arguments.
    #[arg(last = true, value_name = "ARGS")]
    args: Vec<String>,
}

#[derive(Debug, Args)]
struct NameArgs {
    /// Task name, as `rimz loop list` prints it.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::loop_tasks
    ))]
    name: String,
}

#[derive(Debug, Args)]
struct NamesArgs {
    /// Task names, as `rimz loop list` prints them.
    #[arg(required = true, num_args = 1.., value_name = "NAME", add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::loop_tasks
    ))]
    names: Vec<String>,
}

#[derive(Debug, Args)]
struct RunArgs {
    name: String,
    #[arg(long, hide = true)]
    cwd: Option<PathBuf>,
    #[arg(long, hide = true)]
    signal_json: Option<String>,
    #[arg(long, hide = true, conflicts_with = "signal_json")]
    condition_json: Option<String>,
    #[arg(long, hide = true, conflicts_with_all = ["signal_json", "condition_json", "cwd"])]
    drain: bool,
}

#[derive(Debug, Args)]
struct ScopeArgs {
    /// Task names, as `rimz loop list` prints them.
    #[arg(
        required_unless_present = "all",
        num_args = 1..,
        value_name = "NAME",
        add = clap_complete::ArgValueCandidates::new(crate::cli::complete::loop_tasks)
    )]
    names: Vec<String>,
    /// Apply to all machine tasks and this project's state and project tasks.
    #[arg(long, conflicts_with = "names")]
    all: bool,
}

#[derive(Debug, Args)]
struct PauseArgs {
    /// Task name, as `rimz loop list` prints it.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::loop_tasks
    ))]
    name: String,
    /// Lift the pause automatically after a duration such as `2h`; use disable for indefinite
    /// holds.
    #[arg(long = "for", value_name = "DUR", required = true)]
    pause_for: String,
}

#[derive(Debug, Args)]
struct FireArgs {
    /// Task name, as `rimz loop list` prints it.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::loop_tasks
    ))]
    name: String,
    /// Fire as if this signal had triggered the task; nothing is emitted and no other task wakes.
    #[arg(long, value_name = "NAME", value_parser = |raw: &str| raw.parse::<rimz::store::event::SignalName>())]
    signal: Option<rimz::store::event::SignalName>,
    /// The pretend signal's payload: a JSON object, not an output switch.
    #[arg(long, value_name = "OBJECT", requires = "signal")]
    json: Option<String>,
}

#[derive(Debug, Args)]
struct RenameArgs {
    /// Task name, as `rimz loop list` prints it.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::loop_tasks
    ))]
    name: String,
    /// The new name: letters, digits, `-`, and `_`.
    new_name: String,
}

#[derive(Debug, Args)]
struct ShowArgs {
    /// Print the task, worktree conditions, launch memory and run history as JSON.
    #[arg(long)]
    json: bool,
    /// Unfold every folded row in the WORKTREES table, one row per worktree.
    #[arg(long)]
    all: bool,
    /// Task name, as `rimz loop list` prints it.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::loop_tasks
    ))]
    name: String,
    /// Number of recent history rows to show, newest first, after repeats fold.
    #[arg(short = 'n', long = "runs", default_value_t = 10)]
    runs: usize,
}

#[derive(Debug, Args)]
struct LogsArgs {
    /// Task name, as `rimz loop list` prints it.
    #[arg(add = clap_complete::ArgValueCandidates::new(
        crate::cli::complete::loop_tasks
    ))]
    name: String,
    /// Number of recent blocks to print after folding and filtering.
    #[arg(short = 'n', long = "runs", default_value_t = 10)]
    runs: usize,
    /// Print only runs that failed.
    #[arg(long)]
    failed: bool,
    /// Include sibling signals heard without firing the task.
    #[arg(long)]
    heard: bool,
}

/// The start directory's workspace, or an empty-dir caller's checkout, which holds its lane.
///
/// The caller's record decides, not the start path: a symlinked RimZ home
/// resolves the empty dir to a path outside `empty_dir_root()`.
fn resolve_caller_workspace() -> Result<rimz::ResolvedWorkspace> {
    let workspace = WorkspaceResolver::resolve(".", None)?;
    let Ok(room) = WorkspaceResolver::resolve_participant(".", None) else {
        return Ok(workspace);
    };
    let Ok(Some(store)) = crate::cli::open_existing_store(&room) else {
        return Ok(workspace);
    };
    let Ok(snapshot) = store.snapshot_cached() else {
        return Ok(workspace);
    };
    let Ok(caller) = rimz::harness::ancestry::resolve_calling_agent(&snapshot.agents) else {
        return Ok(workspace);
    };
    let Some(checkout) = caller.checkout.as_deref() else {
        return Ok(workspace);
    };
    WorkspaceResolver::resolve(checkout, None)
        .with_context(|| format!("resolving the caller's checkout `{checkout}`"))
}

impl LoopArgs {
    /// Whether this command forwards to the host wrapper when run inside a mount view.
    pub(super) fn forward_spec(&self) -> Option<super::ForwardSpec> {
        match self.command {
            LoopSubcmd::Add(_) | LoopSubcmd::Fire(_) => Some(super::ForwardSpec::standard()),
            LoopSubcmd::Run(_) => Some(super::ForwardSpec::detached("loop run")),
            LoopSubcmd::Tick => Some(super::ForwardSpec::detached("loop tick")),
            _ => None,
        }
    }
}

pub fn run(args: LoopArgs, globals: &GlobalFlags) -> Result<()> {
    match args.command {
        LoopSubcmd::CheckExec { command, argv } => {
            use std::os::unix::process::CommandExt;

            nix::unistd::setsid().context("detaching loop check from the caller's terminal")?;
            let mut child = match (&command, argv.split_first()) {
                (Some(command), _) => {
                    let mut child = std::process::Command::new("sh");
                    child.args(["-c", command]);
                    child
                }
                (None, Some((program, args))) => {
                    let mut child = std::process::Command::new(program);
                    child.args(args);
                    child
                }
                (None, None) => anyhow::bail!("check-exec needs --command or a program"),
            };
            Err(child.exec().into())
        }
        LoopSubcmd::Add(args) => add::add(*args),
        LoopSubcmd::Remove(args) => args
            .names
            .iter()
            .try_for_each(|name| add::remove(name, globals)),
        LoopSubcmd::Rename(args) => add::rename(&args.name, &args.new_name, globals),
        LoopSubcmd::Pause(args) => add::pause(args, globals),
        LoopSubcmd::Enable(args) => add::enable(args, globals),
        LoopSubcmd::Disable(args) => add::disable(args, globals),
        LoopSubcmd::Stop(args) => stop::stop(&args.name, globals),
        LoopSubcmd::List(args) => list::run(args, globals),
        LoopSubcmd::Watch => watch::watch(globals),
        LoopSubcmd::Show(args) => render::show(args, globals),
        LoopSubcmd::Explain(args) => explain::run(args),
        LoopSubcmd::Logs(args) => render::logs(args, globals),
        LoopSubcmd::Fire(args) => {
            // Parsed here, not by clap, whose refusal would echo an oversize payload whole.
            let payload = rimz::harness::signal::parse_payload(args.json.as_deref())
                .map_err(|err| crate::cli::usage::UsageError::new(err.to_string()))?;
            run_tasks::run_one(
                RunArgs {
                    name: args.name,
                    cwd: None,
                    signal_json: None,
                    condition_json: None,
                    drain: false,
                },
                LoopRunMode::Manual,
                args.signal.map(|name| rimz::harness::signal::Signal {
                    name,
                    payload,
                    source: rimz::store::event::SignalSource::Cli,
                    watch: None,
                }),
                globals,
            )
        }
        LoopSubcmd::Run(args) => run_tasks::run_one(args, LoopRunMode::Scheduled, None, globals),
        LoopSubcmd::Settle => {
            if let Some(root) = project_root_for_globals(globals) {
                rimz::launcher::task_fire::settle_open_fires(&root);
            }
            Ok(())
        }
        LoopSubcmd::Tick => timer::tick(),
        LoopSubcmd::Timer(args) => timer::run(args.command),
    }
}

// ---- add / remove -----------------------------------------------------------

fn project_root_for_globals(globals: &GlobalFlags) -> Option<PathBuf> {
    let workspace = match WorkspaceResolver::resolve(".", globals.root.clone()) {
        Ok(workspace) => workspace,
        Err(err) => {
            tracing::debug!(error = %err, "loop command using machine-only tasks");
            return None;
        }
    };
    Some(workspace.project_root)
}

/// The caller's project root and the run in flight there for `name`, a task with
/// no row: a fired one-shot whose row its run consumed.
fn in_flight_without_row(
    name: &str,
    globals: &GlobalFlags,
) -> Result<Option<(PathBuf, InFlightRun)>> {
    let Some(root) = project_root_for_globals(globals) else {
        return Ok(None);
    };
    Ok(in_flight_run(name, &root)?.map(|in_flight| (root, in_flight)))
}

fn task_catalog(globals: &GlobalFlags) -> Result<TaskCatalog> {
    let project_root = project_root_for_globals(globals);
    TaskCatalog::load(project_root.as_deref())
}

fn stop_active_run(
    name: &str,
    root: &Path,
    globals: &GlobalFlags,
) -> Result<(schedule::run_control::StopOutcome, Option<String>)> {
    let mut pane_open = None;
    let outcome = schedule::run_control::stop_task(name, root, |workspace, paths, record| {
        let Some(record) = record else {
            return Ok(());
        };
        pane_open = stop_owned_run(name, workspace, paths, record, globals)?;
        Ok(())
    });
    let (outcome, transition) = match (outcome, &pane_open) {
        (Err(err), Some(open)) => return Err(err.context(open.clone())),
        (outcome, _) => outcome?,
    };
    run_tasks::handle_run_transition(name, root, transition);
    Ok((outcome, pane_open))
}

/// Stop a supervised run task `name` owns; a stop that cancelled the run but could not
/// confirm its agent stopped is returned for the caller to report once the rest of its
/// stop is done.
fn stop_owned_run(
    name: &str,
    workspace: Option<&rimz::ResolvedWorkspace>,
    paths: StatePaths,
    record: &rimz::store::run::RunRecord,
    globals: &GlobalFlags,
) -> Result<Option<String>> {
    // A kept run's wrapper ends its provider on the cancel and holds the pane, as the
    // collection of the fire's ended run leaves it; only its own stop closes that pane.
    let Some(workspace) = workspace.filter(|_| !record.keep) else {
        let id = paths.workspace_id.clone();
        let store = crate::cli::open_existing_store_at(paths)?
            .with_context(|| crate::cli::no_room(format_args!("for workspace {id}")))?;
        crate::cli::supervised::cancel_supervised_run(&store, record)?;
        return Ok(None);
    };
    let ctx = crate::cli::Ctx::for_workspace(paths.workspace_id, workspace.mux_hint)?;
    let label = record
        .agent_name
        .as_deref()
        .unwrap_or(record.run_id.as_str());
    // The run is cancelled; still finish the ladder before reporting the agent only a
    // rerun of the run's own stop can finish.
    let Err(err) =
        crate::cli::agents_cmd::stop_run_agent(&ctx, globals, record)?.into_result(label)
    else {
        return Ok(None);
    };
    // The command names the run's room: a shell that pastes it can be pinned to another.
    let root = workspace.project_root.display().to_string();
    let args = [
        "rimz",
        "--root",
        &root,
        "agents",
        "stop",
        record.run_id.as_str(),
    ];
    Ok(Some(format!(
        "loop `{name}`: {err:#}; run `{}` to finish the stop",
        shlex::try_join(args)?
    )))
}

fn load_task(name: &str, globals: &GlobalFlags) -> Result<Option<LoadedTask>> {
    Ok(task_catalog(globals)?.visible().get(name).cloned())
}

/// What task `id`'s fires launched that is still alive in the room at `root`, with the room's
/// audit rows its agents are addressed among; no room reads no agents.
fn alive_launches(
    id: &rimz::ids::TaskId,
    root: &Path,
) -> Result<(
    Vec<schedule::launches::AliveLaunch>,
    Vec<rimz::agents::AgentState>,
)> {
    let paths = StatePaths::for_project_root(root)?;
    let rows = match crate::cli::open_existing_store_at(paths.clone())? {
        Some(store) => store.audit_rows()?.iter().cloned().collect(),
        None => Vec::new(),
    };
    let alive = schedule::launches::alive(id, &paths, rows.iter())?;
    Ok((alive, rows))
}

/// The id of the record task `name` is bound to: its row's (live, else the newest retired one),
/// or, with no row, the room at `root`'s; `None` with no record, or while the record does not
/// read.
fn task_id(
    name: &str,
    task: Option<&LoadedTask>,
    root: Option<&Path>,
) -> Option<rimz::ids::TaskId> {
    let records = task_record::load().ok()?;
    match task {
        Some(task) => records.named(&task.key(name)),
        None => records.named_in(root?, name),
    }
    .map(|(id, _)| id.clone())
}

/// Task `name`'s timing, its record bound to `key`, read from the room's stamps.
fn observe_task_timing(
    (key, name): (&str, &str),
    task: &LoadedTask,
    (stamps, records): (&BTreeMap<String, Timestamp>, &TaskRecords),
    arming: Option<&Arming>,
    now_zoned: &jiff::ZonedDateTime,
) -> schedule::TaskTiming {
    let last_fire = schedule::attention::stamp(stamps, records, key, name).copied();
    let timing = schedule::TaskTiming::evaluate(
        task.trigger(),
        task.source(),
        task.held(),
        last_fire,
        arming,
        now_zoned,
    );
    condition::observe((key, name), task.entry(), timing, now_zoned.timestamp())
}

fn task_next_fire_text(
    name: &str,
    task: &LoadedTask,
    arming: Option<&Arming>,
    now: &jiff::ZonedDateTime,
) -> Option<String> {
    let runtime = runtime_for_root(&task.entry().resolved_root())?;
    let stamps = schedule::last_stamps(&runtime);
    let records = task_record::load().unwrap_or_default();
    observe_task_timing(
        (&task.key(name), name),
        task,
        (&stamps, &records),
        arming,
        now,
    )
    .next_fire_text(now.timestamp())
}

fn finish_project_mutation(
    out: &mut impl Write,
    trust: &ProjectTrustMutation,
    added_task: Option<(&Path, &str)>,
) -> Result<()> {
    finish_project_mutation_with_config_root(
        out,
        trust,
        added_task,
        &rimz::disk::paths::rimz_home(),
    )
}

fn write_granted_add_receipt(
    out: &mut impl Write,
    project_root: &Path,
    task_name: &str,
    config_root: &Path,
) -> Result<()> {
    if let Some(refusal) = rimz::config::effective::project_tasks(project_root, config_root)?
        .and_then(|mut project| project.held.remove(task_name))
    {
        writeln!(out, "trust: granted — task enabled, but {refusal}")?;
    } else {
        writeln!(out, "trust: granted — task enabled and ready to fire")?;
    }
    Ok(())
}

fn finish_project_mutation_with_config_root(
    out: &mut impl Write,
    trust: &ProjectTrustMutation,
    added_task: Option<(&Path, &str)>,
    config_root: &Path,
) -> Result<()> {
    match trust {
        ProjectTrustMutation::Granted => {
            if let Some((project_root, task_name)) = added_task {
                write_granted_add_receipt(out, project_root, task_name, config_root)?;
            } else {
                writeln!(out, "trust: granted")?;
            }
        }
        ProjectTrustMutation::Kept => {
            writeln!(out, "trust: kept")?;
        }
        ProjectTrustMutation::Held { project_root, item } => {
            if std::io::stdin().is_terminal()
                && let Some(offer) = trust::item_offer(project_root, std::slice::from_ref(item))?
                && crate::cli::trust::offer_inline_grant(&offer, "grant trust now?")?
            {
                if let Some((project_root, task_name)) = added_task {
                    write_granted_add_receipt(out, project_root, task_name, config_root)?;
                }
                return Ok(());
            }
            let selector = item.display_escaped();
            writeln!(
                out,
                "trust: held — {selector} stays inert until you run `rimz trust grant {selector}` (review with `rimz trust`)"
            )?;
        }
    }
    Ok(())
}

fn pause_until_text(until: Timestamp, now: Timestamp) -> String {
    let local = until.to_zoned_datetime(MachineConfig::load_lenient().time_zone());
    format!(
        "{} ({})",
        ui::rel_until(until, now),
        local.strftime("%a %H:%M")
    )
}

pub(super) struct StatusCell {
    pub(super) glyph: String,
    pub(super) word: &'static str,
    pub(super) style: anstyle::Style,
}

impl StatusCell {
    pub(super) fn text(&self) -> String {
        format!("{} {}", self.glyph, self.word)
    }

    pub(super) fn cell(&self) -> ui::Cell {
        ui::cell(self.text()).fg(self.style)
    }
}

impl std::fmt::Display for StatusCell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}{} {}{}",
            self.style.render(),
            self.glyph,
            self.word,
            self.style.render_reset()
        )
    }
}

pub(super) fn status_cell(
    status: &schedule::attention::Status,
    theme: &rimz::config::ThemeConfig,
) -> StatusCell {
    use rimz::config::GlyphRole;
    use schedule::attention::Status;
    use ui::status::{StateRole, role};

    let style = role(ui::status::loop_task(status));
    let (glyph, word) = match status {
        Status::Ok => (ui::verdict(StateRole::Success).0.to_owned(), "ok"),
        Status::Running => (ui::verdict(StateRole::Working).0.to_owned(), "running"),
        Status::Paused { .. } => (ui::run_mark(StateRole::Waiting).0.to_owned(), "paused"),
        Status::Off | Status::NotEnabled => (ui::run_mark(StateRole::Waiting).0.to_owned(), "off"),
        Status::Waiting => (ui::run_mark(StateRole::Waiting).0.to_owned(), "waiting"),
        Status::Late { .. } => (ui::verdict(StateRole::Waiting).0.to_owned(), "late"),
        Status::Asking(_) => (ui::verdict(StateRole::Waiting).0.to_owned(), "asking"),
        Status::NeedsTrust(_) => (
            rimz::theme::theme_glyphs(theme)(GlyphRole::WorkflowHeld),
            "needs trust",
        ),
        Status::NeedsFix(_) => (
            rimz::theme::theme_glyphs(theme)(GlyphRole::WorkflowHeld),
            "needs fix",
        ),
        Status::NoRoom(_) => (
            rimz::theme::theme_glyphs(theme)(GlyphRole::WorkflowHeld),
            "no room",
        ),
        Status::Failing(_) => (ui::verdict(StateRole::Failed).0.to_owned(), "failing"),
        Status::Disabled { .. } => (ui::verdict(StateRole::Failed).0.to_owned(), "disabled"),
        Status::Invalid(_) => (ui::verdict(StateRole::Failed).0.to_owned(), "invalid"),
        Status::CheckoutGone(_) => (ui::verdict(StateRole::Failed).0.to_owned(), "checkout gone"),
        Status::Lost(_) => (ui::verdict(StateRole::Failed).0.to_owned(), "lost"),
        Status::PrClosed(_) => (ui::verdict(StateRole::Failed).0.to_owned(), "PR closed"),
        Status::NoForge(_) => (ui::verdict(StateRole::Failed).0.to_owned(), "no forge"),
    };
    StatusCell { glyph, word, style }
}

pub(super) fn list_width_for_stdout() -> Option<usize> {
    let tty = std::io::stdout().is_terminal();
    list_width(
        tty,
        tty.then(|| ui::terminal_columns(100)),
        (!tty).then(ui::columns_env).flatten(),
    )
}

pub(super) fn list_width(
    stdout_is_tty: bool,
    probed: Option<usize>,
    columns_env: Option<usize>,
) -> Option<usize> {
    if stdout_is_tty {
        Some(probed.unwrap_or(100))
    } else {
        columns_env
    }
}

pub(super) fn human_cron(raw: &str) -> String {
    let spec = raw.trim();
    match spec.to_ascii_lowercase().as_str() {
        "@hourly" => return "hourly".into(),
        "@daily" | "@midnight" => return "daily".into(),
        "@weekly" => return "weekly".into(),
        "@monthly" => return "monthly".into(),
        "@yearly" | "@annually" => return "yearly".into(),
        _ => {}
    }
    let fields: Vec<&str> = spec.split_whitespace().collect();
    if let [min, hour, "*", "*", "*"] = fields.as_slice() {
        if *min == "*" && *hour == "*" {
            return "every minute".into();
        }
        if *hour == "*"
            && let Some(step) = min.strip_prefix("*/").and_then(|n| n.parse::<u32>().ok())
        {
            return if step == 1 {
                "every minute".into()
            } else if step > 1 {
                format!("every {step}m")
            } else {
                format!("cron `{spec}`")
            };
        }
        if *min == "0" && *hour == "*" {
            return "hourly".into();
        }
        if *hour == "*"
            && let Ok(minute) = min.parse::<u32>()
            && minute < 60
        {
            return format!("hourly at :{minute:02}");
        }
        if *min == "0"
            && let Some(step) = hour.strip_prefix("*/").and_then(|n| n.parse::<u32>().ok())
        {
            return if step == 1 {
                "hourly".into()
            } else if step > 1 {
                format!("every {step}h")
            } else {
                format!("cron `{spec}`")
            };
        }
        if *min == "0" && *hour == "0" {
            return "daily".into();
        }
        if let (Ok(minute), Ok(hour)) = (min.parse::<u32>(), hour.parse::<u32>())
            && minute < 60
            && hour < 24
        {
            return format!("daily at {hour:02}:{minute:02}");
        }
    }
    format!("cron `{spec}`")
}

pub(super) fn cron_slot_unit(raw: &str) -> Option<&'static str> {
    let spec = raw.trim();
    match spec.to_ascii_lowercase().as_str() {
        "@hourly" => return Some("hourly"),
        "@daily" | "@midnight" => return Some("daily"),
        "@weekly" => return Some("weekly"),
        "@monthly" => return Some("monthly"),
        "@yearly" | "@annually" => return Some("yearly"),
        _ => {}
    }
    let fields: Vec<&str> = spec.split_whitespace().collect();
    if let [min, hour, "*", "*", "*"] = fields.as_slice() {
        if (*hour == "*" && min.parse::<u32>().is_ok_and(|minute| minute < 60))
            || (*min == "0" && *hour == "*/1")
        {
            return Some("hourly");
        }
        if min.parse::<u32>().is_ok_and(|minute| minute < 60)
            && hour.parse::<u32>().is_ok_and(|hour| hour < 24)
        {
            return Some("daily");
        }
    }
    None
}
