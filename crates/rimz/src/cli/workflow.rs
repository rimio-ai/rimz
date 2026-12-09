//! `rimz workflow`: start a workflow script's run, read and steer runs, and check or try a script
//! without starting one. Runs go through [`rimz::launcher::workflow_start`] and
//! [`rimz::launcher::workflow_wait`].

use std::io::Write;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use jiff::Timestamp;
use rimz::disk::paths;
use rimz::ids::WorkflowRunId;
use rimz::launcher::workflow_start::{
    self, CatalogEntry, CatalogOrigin, CatalogStatus, StartBy, StartRequest,
};
use rimz::launcher::workflow_wait::{self, RunReading, WaitMode, WaitStop};
use rimz::store::workflow_run::{self as records, Ending, Origin, Record, Starter};
use serde_json::{Value, json};

use super::render::{self, palette};
use crate::cli::render::announce::{MESSAGE_STOP_EXIT, write_message_stop};
use crate::cli::usage::UsageError;

mod replay;
#[cfg(test)]
mod tests;

/// The exit of a wait that returned because a step of an awaited run waits on the user.
const WAITS_ON_USER_EXIT: i32 = 3;
const TIMED_OUT_EXIT: i32 = 124;
const ARGS_STDIN_TERMINAL_REFUSAL: &str = "`--args -` reads JSON from stdin, which is a terminal; pipe or redirect it, e.g. `--args - < job.json`";

#[derive(Debug, Args)]
pub(super) struct WorkflowArgs {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start a workflow's run in the current checkout or a RimZ-owned worktree.
    Run {
        /// Workflow name, from `.rimz/workflows/`, `~/.rimz/workflows/`, or an installed pack, or
        /// a directory or script file.
        #[arg(value_name = "NAME|DIR")]
        target: PathBuf,
        /// Run in this RimZ-owned worktree instead of the current checkout, created from the
        /// configured base when missing.
        #[arg(short = 'w', long, value_name = "WORKTREE")]
        worktree: Option<String>,
        /// The script's global `args`, as JSON, or `-` to read the JSON from stdin.
        #[arg(long, value_name = "JSON|-", allow_hyphen_values = true)]
        args: Option<String>,
        /// Fail the run after this much active time (pauses while an agent or team step waits on
        /// the user): a duration such as `90m`.
        #[arg(long, value_name = "DURATION")]
        timeout: Option<String>,
        /// The most agent and team launches the run may make, restarts included.
        #[arg(long, value_name = "N")]
        max_launches: Option<u32>,
        /// Give up a capacity hold this long after it began, at a step that sets none.
        #[arg(long, value_name = "DURATION")]
        give_up: Option<String>,
        /// Launch past every capacity hold instead of waiting.
        #[arg(long)]
        skip_capacity: bool,
        /// From an agent: tell it nothing when the run ends; join the run with
        /// `rimz workflow wait` instead.
        #[arg(long, conflicts_with = "loop_fire_json")]
        detach: bool,
        /// The fire of a workflow loop task starting this run as the task's own.
        #[arg(long, hide = true, value_name = "JSON")]
        loop_fire_json: Option<String>,
    },
    /// List the runs still going across rooms; with --all, the runs that ended too.
    List {
        /// Add the runs that ended.
        #[arg(long)]
        all: bool,
        /// Print the run records as JSON.
        #[arg(long)]
        json: bool,
    },
    /// List installed workflows with their origin, description, and declared args.
    Catalog {
        /// Print the workflow catalog as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show a run, or one of its steps.
    Show {
        #[arg(value_name = "RUN")]
        id: WorkflowRunId,
        /// Show this step's output, conversation, input, and files.
        #[arg(value_name = "STEP")]
        step: Option<NonZeroU64>,
        /// Unfold long input fields and older conversation entries in the step view.
        #[arg(long, requires = "step")]
        full: bool,
        /// Print the run or step view as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Wait for runs to end, or for a step of one to wait on the user.
    Wait {
        #[arg(value_name = "RUN", required = true, num_args = 1..)]
        runs: Vec<WorkflowRunId>,
        /// Return when the first run ends instead of all of them.
        #[arg(long)]
        any: bool,
        /// Give up after this long, exiting 124 and leaving the runs going. An agent's wait
        /// also exits 75 when a prompt for it is queued.
        #[arg(long, value_name = "DURATION", value_parser = super::supervised::parse_timeout)]
        timeout: Option<Duration>,
        /// Print each run's outcome as JSON.
        #[arg(long)]
        json: bool,
    },
    /// End a run canceled, and stop its work.
    Cancel {
        #[arg(value_name = "RUN")]
        id: WorkflowRunId,
    },
    /// Run an ended run again from the first call that must run.
    Resume {
        #[arg(value_name = "RUN")]
        id: WorkflowRunId,
        /// A new timeout, counted from now (clears any paused timeout).
        #[arg(long, value_name = "DURATION")]
        timeout: Option<String>,
        /// A new launch cap.
        #[arg(long, value_name = "N")]
        max_launches: Option<u32>,
    },
    /// Check that a workflow's script loads, and print its name and description.
    Validate {
        /// Workflow name, or a directory or script file.
        #[arg(value_name = "NAME|DIR")]
        target: PathBuf,
    },
    /// Replay a workflow script over answers written by hand, starting nothing.
    Try {
        /// Workflow directory (its `workflow.js`), or one script file.
        #[arg(value_name = "DIR|FILE")]
        path: PathBuf,
        /// The script's global `args`, as JSON, or `-` to read the JSON from stdin.
        #[arg(long, value_name = "JSON|-", allow_hyphen_values = true)]
        args: Option<String>,
        /// JSON Lines file whose line n answers call n: `{"result": ...}` or
        /// `{"failure": {"cause": "exit", ...}}`.
        #[arg(long, value_name = "FILE")]
        answers: Option<PathBuf>,
    },
    /// Print TypeScript declarations for the globals of a workflow script.
    Types,
    #[command(hide = true)]
    Advance { id: WorkflowRunId },
    #[command(hide = true)]
    Host {
        id: WorkflowRunId,
        step: u64,
        attempt: u32,
    },
}

impl WorkflowArgs {
    pub(super) fn is_run(&self) -> bool {
        matches!(self.command, Command::Run { .. })
    }

    /// Whether this command forwards to the host wrapper when run inside a mount view.
    pub(super) fn forward_spec(&self) -> Option<super::ForwardSpec> {
        match &self.command {
            Command::Run { args, .. } => {
                let stdin = args.as_deref() == Some("-");
                Some(super::ForwardSpec {
                    wants_stdin: stdin,
                    refuse_terminal_stdin: stdin.then_some(ARGS_STDIN_TERMINAL_REFUSAL),
                    ..super::ForwardSpec::standard()
                })
            }
            Command::Resume { .. } => Some(super::ForwardSpec::standard()),
            Command::Advance { .. } => Some(super::ForwardSpec::detached("workflow advance")),
            _ => None,
        }
    }
}

pub(super) fn run(args: WorkflowArgs, globals: &super::GlobalFlags) -> Result<()> {
    match args.command {
        Command::Run {
            target,
            worktree,
            args,
            timeout,
            max_launches,
            give_up,
            skip_capacity,
            detach,
            loop_fire_json,
        } => {
            let args = parse_args(args.as_deref())?;
            let ctx = super::ctx::Ctx::open(globals)?;
            let by = match loop_fire_json {
                Some(raw) => task_start(&raw)?,
                None => caller(&ctx.store, detach)?,
            };
            let machine = super::machine_config();
            let started = workflow_start::start(
                StartRequest {
                    target: &target,
                    args,
                    worktree: worktree.as_deref(),
                    worktree_arg: "-w",
                    checkout: None,
                    timeout,
                    max_launches,
                    give_up,
                    skip_capacity,
                    by,
                    inline: true,
                    workspace: &ctx.workspace,
                    store: &ctx.store,
                    machine: &machine,
                },
                &mut super::launch_interaction::CliInteraction,
            )?;
            let Some(id) = started else {
                return Ok(());
            };
            let mut out = render::out();
            writeln!(out, "{id}")?;
            writeln!(out, "→ rimz workflow show {id}")?;
            Ok(())
        }
        Command::List { all, json } => list(all, json),
        Command::Catalog { json } => catalog(json, globals),
        Command::Show {
            id,
            step,
            full,
            json,
        } => show(&id, step.map(NonZeroU64::get), full, json, globals),
        Command::Wait {
            runs,
            any,
            timeout,
            json,
        } => wait(&runs, any, timeout, json, globals),
        Command::Cancel { id } => {
            let (state, _) = locate(&id)?;
            workflow_start::refuse_unwritable_home("canceled")?;
            workflow_start::cancel(&state, &id)?;
            writeln!(render::out(), "canceled workflow run {id}")?;
            Ok(())
        }
        Command::Resume {
            id,
            timeout,
            max_launches,
        } => {
            let (state, _) = locate(&id)?;
            workflow_start::refuse_unwritable_home("resumed")?;
            workflow_start::resume(&state, &id, timeout.as_deref(), max_launches)?;
            writeln!(
                render::out(),
                "resumed workflow run {id}\n→ rimz workflow show {id}"
            )?;
            Ok(())
        }
        Command::Validate { target } => validate(&target, globals),
        Command::Try {
            path,
            args,
            answers,
        } => {
            let args = parse_args(args.as_deref())?;
            let project_root = resolve_project_root(globals)?;
            replay::run(&path, args.as_ref(), answers.as_deref(), &project_root)
        }
        Command::Types => Ok(std::io::stdout()
            .lock()
            .write_all(rimz::harness::block::typescript().as_bytes())?),
        Command::Advance { id } => {
            let ctx = super::ctx::Ctx::open(globals)?;
            workflow_start::advance(ctx.store.paths(), &id)
        }
        Command::Host { id, step, attempt } => {
            let ctx = super::ctx::Ctx::open(globals)?;
            workflow_start::host(ctx.store.paths(), &id, step, attempt)
        }
    }
}

/// Parse `--args`: bare `-` reads the JSON value from stdin (refusing a terminal or empty input);
/// any other raw token is inline JSON.
fn parse_args(raw: Option<&str>) -> Result<Option<Value>> {
    use std::io::{IsTerminal as _, Read as _};

    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw != "-" {
        return serde_json::from_str(raw)
            .map(Some)
            .map_err(|error| UsageError::new(format!("`--args` is not JSON: {error}")).into());
    }
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(UsageError::new(ARGS_STDIN_TERMINAL_REFUSAL.to_owned()).into());
    }
    let mut input = Vec::new();
    stdin
        .lock()
        .read_to_end(&mut input)
        .context("reading `--args -` from stdin")?;
    if input.trim_ascii().is_empty() {
        return Err(UsageError::new(
            "`--args -`: stdin is empty; pipe the JSON in, e.g. `--args - < job.json`".to_owned(),
        )
        .into());
    }
    serde_json::from_slice(&input)
        .map(Some)
        .map_err(|error| UsageError::new(format!("`--args -`: stdin is not JSON: {error}")).into())
}

/// Who a start from this process is by: the calling run when running a step command, the agent it
/// runs under, or a person.
fn caller(store: &rimz::Store, detach: bool) -> Result<StartBy> {
    if let Some(raw) = rimz::harness::ancestry::workflow_run_env() {
        let run = WorkflowRunId::parse(&raw)
            .with_context(|| format!("invalid RIMZ_WORKFLOW_RUN `{raw}`; nothing was started"))?;
        return Ok(StartBy::Run { run });
    }
    let under_agent = store.snapshot().is_ok_and(|snapshot| {
        rimz::harness::ancestry::resolve_calling_agent(&snapshot.agents).is_ok()
    });
    if under_agent {
        Ok(StartBy::Agent { detach })
    } else {
        Ok(StartBy::Hand)
    }
}

/// A loop task's start, from the fire's `--loop-fire-json`.
fn task_start(raw: &str) -> Result<StartBy> {
    match serde_json::from_str::<Starter>(raw).context("decoding --loop-fire-json")? {
        Starter::Task {
            task,
            fire,
            evidence,
            facts,
            manual,
            booked_by,
            on,
        } => Ok(StartBy::Task {
            task,
            fire,
            evidence,
            facts,
            manual,
            booked_by,
            on,
        }),
        Starter::Hand | Starter::Agent { .. } => bail!("--loop-fire-json names no loop fire"),
    }
}

/// `rimz loop add --workflow`'s check: the tail names an installed script workflow by its name,
/// fits its `meta.args` schema if it declares one, and asks for nothing a task's fire decides.
pub(super) fn check_loop_launch(
    args: &WorkflowArgs,
    place: &super::loop_launch::LoopLaunchPlace<'_>,
) -> Result<super::loop_launch::LoopLaunch> {
    let Command::Run {
        target,
        worktree,
        args,
        detach,
        loop_fire_json,
        ..
    } = &args.command
    else {
        bail!("the tail does not parse as `rimz workflow run`");
    };
    if loop_fire_json.is_some() {
        bail!("--loop-fire-json is the fire's own; remove it from the tail");
    }
    if *detach {
        bail!("--detach drops the report a task's run owes it; remove --detach");
    }
    if args.as_deref() == Some("-") {
        bail!(
            "`--args -` reads a fire's stdin, which is empty; book the value with `--args \"$(cat job.json)\"`, or pass a path in args and read it in a workflow `shell` step"
        );
    }
    let mut components = target.components();
    let Some(name) = (match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => name.to_str(),
        _ => None,
    }) else {
        bail!(
            "`{}` is a path; --workflow takes an installed workflow's name",
            target.display()
        );
    };
    let args = parse_args(args.as_deref())?;
    workflow_start::check_installed_args(name, args.as_ref(), place.project_root)?;
    if worktree.is_some() && place.each_worktree {
        bail!("-w in the tail places the run, and --each-worktree places each fire");
    }
    Ok(super::loop_launch::LoopLaunch {
        worktree: worktree.clone(),
        ..Default::default()
    })
}

/// The room that holds run `id`, and its record.
fn locate(id: &WorkflowRunId) -> Result<(rimz::StatePaths, Record)> {
    for state in paths::recorded_rooms_under(&paths::rimz_home())? {
        if let Some(record) = records::load(&state.workflow_run(id))? {
            return Ok((state, record));
        }
    }
    Err(UsageError::new(format!("unknown workflow run {id}")).into())
}

/// Every run of every room, the newest first.
/// Where a run lists: one that waits on the user first, then the newest first.
fn listed_order(waits: bool, created_at: Timestamp) -> impl Ord {
    (std::cmp::Reverse(waits), std::cmp::Reverse(created_at))
}

fn workflow_name(record: &Record) -> String {
    record.origin.label()
}

fn list(all: bool, json: bool) -> Result<()> {
    let mut listed = Vec::new();
    for state in paths::recorded_rooms_under(&paths::rimz_home())? {
        let room = records::list(&state)?
            .into_iter()
            .filter(|record| all || record.ended.is_none())
            .collect::<Vec<_>>();
        let store = match room.iter().any(|record| record.ended.is_none()) {
            true => super::open_existing_store_at(state)?,
            false => None,
        };
        listed.extend(
            room.into_iter()
                .map(|record| workflow_wait::read(store.as_ref(), record)),
        );
    }
    listed.sort_by_key(|reading| {
        listed_order(reading.asking_step().is_some(), reading.record().created_at)
    });
    let runs: Vec<Record> = listed.into_iter().map(RunReading::into_record).collect();
    if json {
        return render::json_pretty(&runs);
    }
    let now = Timestamp::now();
    let mut table = render::Table::new(["RUN", "WORKFLOW", "STATE", "OPEN", "STARTED", "CHECKOUT"]);
    for record in &runs {
        table.row([
            render::cell(record.id.as_str()),
            render::cell(render::one_line(&workflow_name(record))),
            render::cell(record.state()),
            render::cell(record.open.len().to_string()),
            render::cell(render::rel_age(record.created_at, now)),
            render::cell(record.checkout.display().to_string()),
        ]);
    }
    table.render(&mut render::out())?;
    Ok(())
}

/// Resolve the project root for roomless workflow verbs (`catalog`, `validate`, `try`), honoring
/// an active room pin when invoked inside a room pane so they match `rimz workflow run`.
fn resolve_project_root(globals: &super::GlobalFlags) -> Result<PathBuf> {
    let workspace =
        rimz::workspace::WorkspaceResolver::resolve_participant(".", globals.root.clone())
            .context("resolving current workspace")?;
    Ok(workspace.project_root)
}

fn catalog(json: bool, globals: &super::GlobalFlags) -> Result<()> {
    let project_root = resolve_project_root(globals)?;
    let entries = workflow_start::catalog(&project_root)?;
    if json {
        return render::json_pretty(&entries);
    }
    if entries.is_empty() {
        let dir = paths::workflows_dir_under(&paths::agents_home());
        return render::finish(writeln!(
            render::out(),
            "No workflows installed. Add .rimz/workflows/<name>/workflow.js, {}/<name>/workflow.js, or install a pack with `rimz packs install crew`.",
            dir.display()
        ));
    }
    render::finish(render_catalog(&entries, &mut render::out()))
}

fn render_catalog(entries: &[CatalogEntry], w: &mut impl Write) -> std::io::Result<()> {
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            writeln!(w)?;
        }
        let (base_label, base_style) = match &entry.origin {
            CatalogOrigin::Repo {
                overrides_home,
                overrides,
            } => {
                let mut overridden = Vec::new();
                if *overrides_home {
                    overridden.push("home");
                }
                overridden.extend(overrides.iter().map(rimz::packs::PackName::as_str));
                let label = if overridden.is_empty() {
                    "repo".to_owned()
                } else {
                    format!("repo, overrides {}", overridden.join(", "))
                };
                (label, palette::muted())
            }
            CatalogOrigin::Home { overrides } if overrides.is_empty() => {
                ("home".to_owned(), palette::muted())
            }
            CatalogOrigin::Home { overrides } => (
                format!("home, overrides {}", join_pack_names(overrides)),
                palette::muted(),
            ),
            CatalogOrigin::Pack { pack } => (format!("pack: {pack}"), palette::muted()),
            CatalogOrigin::Conflict { packs } => (
                format!("conflict: {}", join_pack_names(packs)),
                palette::alarm(),
            ),
        };
        let (origin_label, origin_style) = match entry.repo_held {
            Some(state) => {
                let held_tag = if matches!(entry.origin, CatalogOrigin::Repo { .. }) {
                    format!("held: {}", state.as_str())
                } else {
                    format!("repo held: {}", state.as_str())
                };
                let style = if matches!(entry.origin, CatalogOrigin::Conflict { .. }) {
                    palette::alarm()
                } else {
                    render::status::trust(state)
                };
                (format!("[{base_label}, {held_tag}]"), style)
            }
            None => (format!("[{base_label}]"), base_style),
        };
        writeln!(
            w,
            "{} {}",
            render::paint(palette::body().bold(), &rimz::packs::one_line(&entry.name)),
            render::paint(origin_style, &origin_label),
        )?;
        match &entry.status {
            CatalogStatus::Loaded { description, args } => {
                let description = rimz::packs::one_line(description);
                if !description.is_empty() {
                    writeln!(w, "  {description}")?;
                }
                let mut kv = render::KeyVals::new().indent(2);
                match args {
                    Some(raw) => {
                        let lines: Vec<Vec<render::Cell>> = raw
                            .lines()
                            .map(|line| vec![render::cell(rimz::packs::one_line(line))])
                            .collect();
                        kv.push_lines("args", lines);
                    }
                    None => {
                        kv.push(
                            "args",
                            render::cell("no args declared").fg(palette::muted()),
                        );
                    }
                }
                kv.render(w)?;
            }
            CatalogStatus::Error { error } => {
                let mut kv = render::KeyVals::new().indent(2);
                kv.push(
                    "error",
                    render::cell(rimz::packs::one_line(error)).fg(palette::alarm()),
                );
                kv.render(w)?;
            }
        }
    }
    Ok(())
}

fn join_pack_names(packs: &[rimz::packs::PackName]) -> String {
    packs
        .iter()
        .map(rimz::packs::PackName::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn show(
    id: &WorkflowRunId,
    step: Option<u64>,
    full: bool,
    json: bool,
    globals: &super::GlobalFlags,
) -> Result<()> {
    let (state, record) = locate(id)?;
    let room_root = rimz::workspace::record::read(&state.workspace_record)
        .ok()
        .map(|ws| ws.project_root);
    let mut shell_flags = globals.clone();
    shell_flags.root = None;
    let shell_home = super::workflow_view::resolve::caller(&shell_flags);
    let foreign_root = room_root
        .as_deref()
        .filter(|root| shell_home.as_ref().map(|home| home.project_root.as_path()) != Some(*root));
    let reader = if foreign_root.is_none() {
        shell_home
            .as_ref()
            .map(|workspace| {
                let store = super::open_existing_store_at(state.clone()).ok().flatten();
                super::current_channel(workspace, store.as_ref()).address_context()
            })
            .unwrap_or_else(|| super::CurrentChannel::Unscoped.address_context())
    } else {
        super::CurrentChannel::Unscoped.address_context()
    };
    let now = Timestamp::now();
    let ctx = super::workflow_view::model::BuildContext {
        state: &state,
        record: &record,
        foreign_root,
        reader: &reader,
        now,
    };
    let opts = super::workflow_view::render::RenderOpts {
        width: super::workflow_view::render::stdout_width(),
        tz: super::machine_config().time_zone(),
        now,
        full,
    };
    if let Some(step) = step {
        let view = super::workflow_view::model::build_step_view(&ctx, step)?;
        if json {
            return render::json_pretty(&view);
        }
        return render::finish(super::workflow_view::render::render_step(
            &mut render::out(),
            &view,
            &opts,
        ));
    }
    let view = super::workflow_view::model::build_run_view(&ctx)?;
    if json {
        return render::json_pretty(&view);
    }
    render::finish(super::workflow_view::render::render_run(
        &mut render::out(),
        &view,
        &opts,
    ))
}

/// Where a run stands for a wait.
enum Reading {
    Ended(Record),
    WaitsOnUser(Record, u64),
    Running(Record),
}

impl Reading {
    fn exit(&self) -> Option<i32> {
        match self {
            Self::Ended(record) => Some(i32::from(record.state() != "done")),
            Self::WaitsOnUser(..) => Some(WAITS_ON_USER_EXIT),
            Self::Running(_) => None,
        }
    }

    fn record(&self) -> &Record {
        match self {
            Self::Ended(record) | Self::WaitsOnUser(record, _) | Self::Running(record) => record,
        }
    }

    fn line(&self) -> String {
        let record = self.record();
        let name = format!(
            "{} ({})",
            record.id,
            render::one_line(&workflow_name(record))
        );
        match self {
            Self::Running(_) => format!("{name}: still running"),
            Self::WaitsOnUser(_, step) => format!("{name}: step {step} waits on you"),
            Self::Ended(_) => match record.ended.as_ref().map(|ended| &ended.ending) {
                Some(Ending::Done { result }) => format!(
                    "{name}: done → {}",
                    super::workflow_view::value::render_one_line_value(result)
                ),
                Some(Ending::Failed {
                    reason,
                    step: Some(step),
                    ..
                }) => {
                    format!(
                        "{name}: failed at step {step}: {}",
                        render::one_line(reason)
                    )
                }
                Some(Ending::Failed {
                    reason, step: None, ..
                }) => {
                    format!("{name}: failed: {}", render::one_line(reason))
                }
                _ => format!("{name}: canceled"),
            },
        }
    }

    fn entry(&self, stop: i32) -> Value {
        let record = self.record();
        let (outcome, step) = match self {
            Self::Running(_) => ("running", None),
            Self::WaitsOnUser(_, step) => ("waits_on_user", Some(*step)),
            Self::Ended(_) => ("ended", None),
        };
        json!({
            "id": record.id,
            "outcome": outcome,
            "step": step,
            "ended": record.ended,
            "exit": self.exit().unwrap_or(stop),
        })
    }
}

impl From<RunReading> for Reading {
    fn from(reading: RunReading) -> Self {
        match reading {
            RunReading::Ended(record) => Self::Ended(record),
            RunReading::Asking { record, step } => Self::WaitsOnUser(record, step),
            RunReading::Running(record) => Self::Running(record),
        }
    }
}

fn wait(
    ids: &[WorkflowRunId],
    any: bool,
    timeout: Option<Duration>,
    json: bool,
    globals: &super::GlobalFlags,
) -> Result<()> {
    let mut caller = rimz::message::announce::WaitCaller::starting_now();
    let ctx = super::ctx::Ctx::open(globals).ok();
    let mode = if any { WaitMode::Any } else { WaitMode::All };
    let deadline = timeout.and_then(|timeout| Instant::now().checked_add(timeout));
    let outcome = workflow_wait::wait(
        ids,
        mode,
        deadline,
        |id| -> Result<RunReading> {
            let (state, record) = locate(id)?;
            let store = if record.ended.is_none() {
                super::open_existing_store_at(state)?
            } else {
                None
            };
            Ok(workflow_wait::read(store.as_ref(), record))
        },
        || {
            ctx.as_ref()
                .and_then(|ctx| caller.queued(&ctx.store, &ctx.workspace.session_name))
        },
    )?;
    let readings: Vec<Reading> = outcome.readings.into_iter().map(Reading::from).collect();
    match outcome.stop {
        WaitStop::Asking { index, .. } => {
            if let Some(asking) = readings.get(index) {
                report(std::slice::from_ref(asking), json, WAITS_ON_USER_EXIT)?;
            }
            std::process::exit(WAITS_ON_USER_EXIT);
        }
        WaitStop::Ended { selected } => {
            if let Some(first) = selected.and_then(|index| readings.get(index)) {
                report(std::slice::from_ref(first), json, 0)?;
                std::process::exit(first.exit().unwrap_or(0));
            }
            report(&readings, json, 0)?;
            std::process::exit(readings.iter().filter_map(Reading::exit).max().unwrap_or(0));
        }
        WaitStop::Interrupted(announcement) => {
            report(&readings, json, MESSAGE_STOP_EXIT)?;
            write_message_stop(&mut render::err(), &announcement)?;
            std::process::exit(MESSAGE_STOP_EXIT);
        }
        WaitStop::TimedOut => {
            report(&readings, json, TIMED_OUT_EXIT)?;
            writeln!(
                render::err(),
                "timed out after {}; the runs still going are left running",
                render::age_label(timeout.unwrap_or_default().as_secs())
            )?;
            std::process::exit(TIMED_OUT_EXIT);
        }
    }
}

fn report(readings: &[Reading], json: bool, stop: i32) -> Result<()> {
    if json {
        let entries = readings.iter().map(|reading| reading.entry(stop));
        return render::json_pretty(&entries.collect::<Vec<_>>());
    }
    let mut out = render::out();
    for reading in readings {
        writeln!(out, "{}", reading.line())?;
    }
    Ok(())
}

/// The script a target names: an installed name's, a directory's `workflow.js`, or a file.
fn script_of(
    origin: &Origin,
    target: &Path,
    project_root: &Path,
) -> Result<(PathBuf, Option<PathBuf>)> {
    let dir = match origin {
        Origin::Name(name) => workflow_start::installed_dir(name, project_root)?
            .ok_or_else(|| anyhow!("{}", workflow_start::not_deployed(target)))?,
        Origin::Path(path) if path.is_dir() => path.clone(),
        Origin::Path(path) => return Ok((path.clone(), None)),
        Origin::Script(_) => unreachable!("a start's target is never script text"),
    };
    Ok((dir.join("workflow.js"), Some(dir)))
}

/// `validate`: the script loads as an ES module (`meta` first, a default-exported function, and
/// any static relative helper imports resolved inside the folder); an installed workflow's
/// embedded definitions load (and an unsafe folder name holds none), and a directory named by
/// path holds none.
fn validate(target: &Path, globals: &super::GlobalFlags) -> Result<()> {
    let project_root = resolve_project_root(globals)?;
    let (origin, held_warning) = workflow_start::resolve_target(target, &project_root)?;
    if let Some(warning) = held_warning.as_deref() {
        writeln!(render::err(), "{warning}")?;
    }
    let (script, dir) = script_of(&origin, target, &project_root)?;
    if let (Origin::Path(_), Some(dir)) = (&origin, &dir) {
        workflow_start::refuse_embedded_trees(dir, None)?;
    }
    let text = std::fs::read_to_string(&script)
        .with_context(|| format!("reading {}", script.display()))?;
    let meta = rimz::harness::workflow_script::loads("workflow.js", &text, dir.as_deref())
        .map_err(|reason| anyhow!("{}: {reason}", script.display()))?;
    if let (Origin::Name(name), Some(dir)) = (&origin, &dir) {
        let machine = crate::cli::machine_config();
        let repo = rimz::trust::repo_workflows(&project_root)?;
        let failures =
            if repo.state == rimz::trust::TrustState::Trusted && repo.folders.contains_key(name) {
                let effective = rimz::config::effective::load(&machine, &project_root)?;
                effective.workflow_embedded_failures(name).to_vec()
            } else {
                let mut covered = std::collections::BTreeSet::new();
                let mut failures = Vec::new();
                for (key, paths) in &machine.notices.failed_definitions {
                    if paths.iter().any(|path| path.starts_with(dir))
                        && let Some(detail) = machine.definition_failure_for(key)
                    {
                        covered.extend(paths.iter().cloned());
                        failures.push(detail);
                    }
                }
                for error in &machine.notices.definition_errors {
                    if error.path.starts_with(dir) && !covered.contains(&error.path) {
                        failures.push(format!("{}: {}", error.path.display(), error.message));
                    }
                }
                failures
            };
        if !failures.is_empty() {
            bail!("{}", failures.join("\n"));
        }
        workflow_start::refuse_embedded_trees(dir, Some(name))?;
    }
    writeln!(render::out(), "{}: {}", meta.name, meta.description)?;
    Ok(())
}
