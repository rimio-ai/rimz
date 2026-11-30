//! `rimz workflow`: start a workflow script's run, read and steer runs, and check or try a script
//! without starting one. Every run goes through [`rimz::launcher::workflow_start`].

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use jiff::Timestamp;
use rimz::disk::paths;
use rimz::ids::WorkflowRunId;
use rimz::launcher::workflow_start::{self, StartBy, StartRequest};
use rimz::store::workflow_run::{self as records, Ending, Origin, Record, Settled, Starter};
use rimz::utils::time::format_local_timestamp;
use serde_json::{Value, json};

use super::render;
use crate::cli::render::announce::{MESSAGE_STOP_EXIT, write_message_stop};
use crate::cli::usage::UsageError;

mod replay;
#[cfg(test)]
mod tests;

/// The exit of a wait that returned because a step of an awaited run waits on the user.
const WAITS_ON_USER_EXIT: i32 = 3;
const TIMED_OUT_EXIT: i32 = 124;

#[derive(Debug, Args)]
pub(super) struct WorkflowArgs {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start a workflow's run in the current checkout or a RimZ-owned worktree.
    Run {
        /// Workflow name, from `~/.rimz/workflows/` or an installed pack, or a directory or
        /// script file.
        #[arg(value_name = "NAME|DIR")]
        target: PathBuf,
        /// Run in this RimZ-owned worktree instead of the current checkout, created from the
        /// configured base when missing.
        #[arg(short = 'w', long, value_name = "WORKTREE")]
        worktree: Option<String>,
        /// The script's global `args`, as JSON.
        #[arg(long, value_name = "JSON", allow_hyphen_values = true, value_parser = json_value)]
        args: Option<Value>,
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
    /// Show a run: its answered steps in order, the open steps and what each waits on, and its
    /// bounds.
    Show {
        #[arg(value_name = "RUN")]
        id: WorkflowRunId,
        /// Print the record and its answers as JSON.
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
    /// Check that a workflow's script loads, and print its `meta`.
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
        /// The script's global `args`, as JSON.
        #[arg(long, value_name = "JSON", allow_hyphen_values = true)]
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
        match self.command {
            Command::Run { .. } | Command::Resume { .. } => Some(super::ForwardSpec::standard()),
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
        Command::Show { id, json } => show(&id, json),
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
        Command::Validate { target } => validate(&target),
        Command::Try {
            path,
            args,
            answers,
        } => replay::run(&path, args.as_deref(), answers.as_deref()),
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

/// `--args`: any JSON value.
fn json_value(raw: &str) -> Result<Value, String> {
    serde_json::from_str(raw).map_err(|error| format!("not JSON: {error}"))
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
/// and asks for nothing a task's fire decides.
pub(super) fn check_loop_launch(
    args: &WorkflowArgs,
    place: &super::loop_launch::LoopLaunchPlace<'_>,
) -> Result<super::loop_launch::LoopLaunch> {
    let Command::Run {
        target,
        worktree,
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
    let mut components = target.components();
    if !matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        bail!(
            "`{}` is a path; --workflow takes an installed workflow's name",
            target.display()
        );
    }
    workflow_start::resolve_target(target)?;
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
        listed.extend(room.into_iter().map(|record| {
            let waits = record.ended.is_none()
                && store
                    .as_ref()
                    .is_some_and(|store| workflow_start::waiting_on_user(store, &record).is_some());
            (waits, record)
        }));
    }
    listed.sort_by_key(|(waits, record)| listed_order(*waits, record.created_at));
    let runs: Vec<Record> = listed.into_iter().map(|(_, record)| record).collect();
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

/// A JSON value on one line, cut to a preview.
fn preview(value: &Value) -> String {
    const CAP: usize = 100;
    let text = value.to_string();
    match text.char_indices().nth(CAP) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
    }
}

fn show(id: &WorkflowRunId, json: bool) -> Result<()> {
    let (state, record) = locate(id)?;
    let answers = records::answers(&state.workflow_run(id), &record)?;
    if json {
        let answers = answers
            .iter()
            .map(|line| {
                let (key, value) = match &line.settled {
                    Settled::Result(value) => ("result", value),
                    Settled::Failure(value) => ("failure", value),
                };
                json!({
                    "number": line.number,
                    "block": line.block,
                    "phase": line.phase,
                    "summary": line.summary,
                    "at": line.at,
                    key: value,
                })
            })
            .collect::<Vec<_>>();
        return render::json_pretty(&json!({ "record": record, "answers": answers }));
    }
    let mut out = render::out();
    writeln!(
        out,
        "{} {} · {}",
        record.id,
        render::one_line(&workflow_name(&record)),
        record.state()
    )?;
    writeln!(out, "checkout {}", record.checkout.display())?;
    writeln!(out, "started {}", format_local_timestamp(record.created_at))?;
    writeln!(
        out,
        "launches {} of {}",
        record.launches, record.bounds.launches
    )?;
    if let Some(expires) = record.bounds.expires {
        match record.bounds.paused {
            Some(paused) => writeln!(
                out,
                "timeout paused since {} (step {} waits on you)",
                format_local_timestamp(paused.since),
                paused.step
            )?,
            None => writeln!(out, "times out {}", format_local_timestamp(expires))?,
        }
    }
    for line in &answers {
        let summary = render::one_line(&line.summary);
        let gap = if summary.is_empty() { "" } else { " " };
        let outcome = match &line.settled {
            Settled::Result(value) => format!("→ {}", preview(value)),
            Settled::Failure(value) => format!("fails {}", preview(value)),
        };
        writeln!(
            out,
            "{} {}{gap}{summary} {outcome} · {}",
            line.number,
            line.block,
            format_local_timestamp(line.at)
        )?;
    }
    for step in record.open.values() {
        let summary = render::one_line(&step.summary);
        let gap = if summary.is_empty() { "" } else { " " };
        writeln!(
            out,
            "{} {}{gap}{summary} · open since {}, waits on {}",
            step.number,
            step.block,
            format_local_timestamp(step.opened),
            step.work.waits_on()
        )?;
    }
    match record.ended.as_ref().map(|ended| &ended.ending) {
        Some(Ending::Done { result }) => writeln!(out, "returned {}", preview(result))?,
        Some(Ending::Failed { reason, .. }) => {
            writeln!(out, "failed: {}", render::one_line(reason))?;
        }
        Some(Ending::Canceled) => writeln!(out, "canceled")?,
        None => {}
    }
    Ok(())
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
                Some(Ending::Done { result }) => format!("{name}: done → {}", preview(result)),
                Some(Ending::Failed { reason, .. }) => {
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

fn read(id: &WorkflowRunId) -> Result<Reading> {
    let (state, record) = locate(id)?;
    if record.ended.is_some() {
        return Ok(Reading::Ended(record));
    }
    let asking = super::open_existing_store_at(state)?
        .and_then(|store| workflow_start::waiting_on_user(&store, &record));
    Ok(match asking {
        Some(step) => Reading::WaitsOnUser(record, step),
        None => Reading::Running(record),
    })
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
    let began = Instant::now();
    loop {
        let readings = ids.iter().map(read).collect::<Result<Vec<_>>>()?;
        let ended = |reading: &Reading| matches!(reading, Reading::Ended(_));
        if let Some(asking) = readings
            .iter()
            .find(|reading| matches!(reading, Reading::WaitsOnUser(..)))
        {
            report(std::slice::from_ref(asking), json, WAITS_ON_USER_EXIT)?;
            std::process::exit(WAITS_ON_USER_EXIT);
        }
        if any && let Some(first) = readings.iter().find(|reading| ended(reading)) {
            report(std::slice::from_ref(first), json, 0)?;
            std::process::exit(first.exit().unwrap_or(0));
        }
        if readings.iter().all(ended) {
            report(&readings, json, 0)?;
            std::process::exit(readings.iter().filter_map(Reading::exit).max().unwrap_or(0));
        }
        if let Some(announcement) = ctx
            .as_ref()
            .and_then(|ctx| caller.queued(&ctx.store, &ctx.workspace.session_name))
        {
            report(&readings, json, MESSAGE_STOP_EXIT)?;
            write_message_stop(&mut render::err(), &announcement)?;
            std::process::exit(MESSAGE_STOP_EXIT);
        }
        if timeout.is_some_and(|timeout| began.elapsed() >= timeout) {
            report(&readings, json, TIMED_OUT_EXIT)?;
            writeln!(
                render::err(),
                "timed out after {}; the runs still going are left running",
                render::age_label(timeout.unwrap_or_default().as_secs())
            )?;
            std::process::exit(TIMED_OUT_EXIT);
        }
        std::thread::sleep(Duration::from_millis(500));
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
fn script_of(origin: &Origin, target: &Path) -> Result<(PathBuf, Option<PathBuf>)> {
    let dir = match origin {
        Origin::Name(name) => workflow_start::installed_dir(name)?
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
fn validate(target: &Path) -> Result<()> {
    let origin = workflow_start::resolve_target(target)?;
    let (script, dir) = script_of(&origin, target)?;
    if let (Origin::Path(_), Some(dir)) = (&origin, &dir) {
        workflow_start::refuse_embedded_trees(dir, None)?;
    }
    let text = std::fs::read_to_string(&script)
        .with_context(|| format!("reading {}", script.display()))?;
    let meta = rimz::harness::workflow_script::loads("workflow.js", &text, dir.as_deref())
        .map_err(|reason| anyhow!("{}: {reason}", script.display()))?;
    if let (Origin::Name(name), Some(dir)) = (&origin, &dir) {
        let machine = crate::cli::machine_config();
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
        if !failures.is_empty() {
            bail!("{}", failures.join("\n"));
        }
        workflow_start::refuse_embedded_trees(dir, Some(name))?;
    }
    writeln!(render::out(), "{}: {}", meta.name, meta.description)?;
    Ok(())
}
