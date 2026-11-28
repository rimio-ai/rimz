//! The one way into a script's run for the CLI, the MCP tools, and the loop runner: start (the
//! lookup, the refusals a start owes, then the run's creation), advance inline, wake by spawning
//! the pass process, cancel, resume, and the command host. Warnings come back as values, so each
//! caller presents them its own way.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

use super::Interaction;
use super::workflow_host::WorkflowRoom;
use crate::config::MachineConfig;
use crate::disk::paths;
use crate::harness::workflow::{self, Deployed};
use crate::harness::workflow_run::{self as engine, Room};
use crate::ids::WorkflowRunId;
use crate::store::workflow_run::{Origin, Record, Starter};
use crate::{ResolvedWorkspace, StatePaths, Store};

/// The definitions a workflow's agent steps resolve against.
pub fn definitions() -> crate::config::definitions::LoadedDefinitions {
    let machine = MachineConfig::load_lenient();
    crate::config::definitions::load(
        &paths::agents_home(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &MachineConfig::config_path(),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    )
}

/// The workflows deployed in the agents home and its installed packs.
pub fn deployed() -> Result<Deployed> {
    let home = paths::agents_home();
    Deployed::load(&home).map_err(|error| {
        anyhow!(
            "reading {}: {error}",
            paths::workflows_dir_under(&home).display()
        )
    })
}

/// Where a workflow target leads: a target of one bare path component is a deployed name,
/// `None` when nothing claims it, and any other target is the directory it spells.
pub fn definition_dir(target: &Path) -> Result<Option<PathBuf>> {
    let mut components = target.components();
    let name = match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => name,
        _ => return Ok(Some(target.to_owned())),
    };
    let Some(name) = name.to_str() else {
        return Ok(None);
    };
    let deployed = deployed()?;
    let found = deployed
        .find(name)
        .map_err(|conflict| anyhow!("{conflict}"))?;
    Ok(found.map(Path::to_owned))
}

/// The refusal for a name no deployed workflow holds.
pub fn not_deployed(name: &Path) -> String {
    let home = paths::workflows_dir_under(&paths::agents_home());
    format!(
        "{}: no workflow of that name in {} or an installed pack",
        name.display(),
        home.display()
    )
}

/// Validate the definition at `dir`: refused with every error, else its warnings.
pub fn validated(dir: &Path, project_root: Option<&Path>) -> Result<Vec<String>> {
    let report = workflow::validate(dir, &definitions(), project_root);
    if !report.errors.is_empty() {
        bail!(
            "{}",
            report
                .errors
                .iter()
                .map(|e| e.message.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    Ok(report.warnings.into_iter().map(|w| w.message).collect())
}

/// Refuses before `action` changes anything when the detached engine could not open the
/// home-wide start lock its first launch takes. It checks RimZ's own needs only.
pub fn refuse_unwritable_home(action: &str) -> Result<()> {
    crate::harness::throttle::probe_queue_lock().map_err(|error| unwritable_home(error, action))
}

fn unwritable_home(error: crate::disk::lock::LockErr, action: &str) -> anyhow::Error {
    let error = anyhow::Error::from(error);
    if crate::harness::home_write::is_read_only(&error) {
        return crate::harness::home_write::hint(error, "rimz workflow", Some(action));
    }
    error.context(format!(
        "nothing was {action}: the detached workflow engine needs this lock"
    ))
}

/// The directory an installed workflow `name` resolves to, the RimZ home's before a pack's,
/// whatever format it holds: none when nothing claims the name.
pub fn installed_dir(name: &str) -> Result<Option<PathBuf>> {
    let found = deployed()?
        .find(name)
        .map_err(|conflict| anyhow!("{conflict}"))?
        .map(Path::to_owned);
    Ok(found)
}

/// The directory of the installed script workflow `name`: one an installed name resolves to
/// that holds a `workflow.js`.
pub(super) fn installed(name: &str) -> Result<Option<PathBuf>> {
    Ok(installed_dir(name)?.filter(|dir| dir.join(SCRIPT).is_file()))
}

const SCRIPT: &str = "workflow.js";

/// The script of the workflow directory `dir`, refused when it holds none: one that still holds
/// a `workflow.toml` is a table-format workflow, whose format RimZ no longer runs.
pub fn require_script(dir: &Path) -> Result<PathBuf> {
    let script = dir.join(SCRIPT);
    if script.is_file() {
        return Ok(script);
    }
    let table = paths::workflow_spec_file(dir);
    if table.is_file() {
        bail!(
            "{} is a table-format workflow, a format RimZ no longer runs; write its steps as a \
             script in {} (`rimz workflow types` prints the globals a script calls)",
            table.display(),
            script.display()
        );
    }
    bail!("{}: no {SCRIPT} here", dir.display())
}

/// Where a start's target leads: a target of one bare path component is an installed name,
/// and any other the directory or script file it spells.
pub fn resolve_target(target: &Path) -> Result<Origin> {
    let mut components = target.components();
    if let (Some(std::path::Component::Normal(name)), None) = (components.next(), components.next())
        && let Some(name) = name.to_str()
    {
        let dir = installed_dir(name)?.ok_or_else(|| anyhow!("{}", not_deployed(target)))?;
        require_script(&dir)?;
        return Ok(Origin::Name(name.to_owned()));
    }
    if target.is_dir() {
        require_script(target)?;
    }
    Ok(Origin::Path(std::path::absolute(target)?))
}

/// Who starts a run, as its caller resolved it.
pub enum StartBy {
    /// A person, from a shell, or a command of another run.
    Hand,
    /// The agent this process runs under, with the call's `detach`.
    Agent { detach: bool },
    /// A loop task's fire.
    Task {
        task: String,
        fire: crate::ids::FireId,
        evidence: Option<String>,
        facts: Value,
        manual: bool,
        booked_by: Vec<crate::agents::LaunchedBy>,
        on: Option<crate::config::CheckOn>,
    },
}

/// One start of a script's run.
pub struct StartRequest<'a> {
    pub target: &'a Path,
    pub args: Option<Value>,
    pub worktree: Option<&'a str>,
    /// How a refusal names `worktree` to this caller: the command's flag or the tool's argument.
    pub worktree_arg: &'a str,
    pub timeout: Option<String>,
    pub max_launches: Option<u32>,
    pub give_up: Option<String>,
    pub skip_capacity: bool,
    pub by: StartBy,
    /// Advance the run in this process, as the short-lived CLI does; otherwise wake it.
    pub inline: bool,
    pub workspace: &'a ResolvedWorkspace,
    pub store: &'a Store,
    pub machine: &'a MachineConfig,
}

/// Start a run after every refusal the start owes: what an agent or task may start, its depth,
/// and a writable home. `None` when the caller declined the checkout.
pub fn start(
    request: StartRequest<'_>,
    interaction: &mut dyn Interaction,
) -> Result<Option<WorkflowRunId>> {
    let state = request.store.paths();
    let (starter, depth) = match request.by {
        StartBy::Hand => (Starter::Hand, 0),
        StartBy::Task {
            task,
            fire,
            evidence,
            facts,
            manual,
            booked_by,
            on,
        } => (
            Starter::Task {
                task,
                fire,
                evidence,
                facts,
                manual,
                booked_by,
                on,
            },
            0,
        ),
        StartBy::Agent { detach } => {
            let (kind, launch, depth) = calling_agent(request.store)?;
            let limit = u32::from(request.machine.agents.max_workflow_depth);
            if depth > limit {
                bail!(
                    "this run would sit {depth} deep, past [agents] max-workflow-depth = {limit}; \
                     nothing was started"
                );
            }
            (
                Starter::Agent {
                    kind,
                    launch,
                    detach,
                },
                depth,
            )
        }
    };
    let origin = resolve_target(request.target)?;
    if !matches!(starter, Starter::Hand) && !matches!(origin, Origin::Name(_)) {
        let who = if matches!(starter, Starter::Task { .. }) {
            "a loop task"
        } else {
            "an agent"
        };
        bail!(
            "{}: {who} starts only a workflow in {} or an installed pack, by its name; run this \
             directory from your own shell, or move it there or install its pack",
            request.target.display(),
            paths::workflows_dir_under(&paths::agents_home()).display()
        );
    }
    refuse_unwritable_home("started")?;
    let checkout = match request.worktree {
        Some(name) => {
            if name.trim().is_empty() {
                bail!("{} takes a worktree name", request.worktree_arg);
            }
            let fire = match &starter {
                Starter::Task { fire, .. } => Some(fire.clone()),
                _ => crate::harness::loop_task::read_fire_env().map(|fire| fire.fire),
            };
            match named_checkout(
                request.workspace,
                request.store,
                request.machine,
                name,
                fire.as_ref(),
                interaction,
            )? {
                Some(checkout) => checkout,
                None => return Ok(None),
            }
        }
        None => request.workspace.worktree_root.clone(),
    };
    let id = WorkflowRunId::new();
    let room = room(state, &id);
    engine::create(
        state,
        &room,
        engine::Start {
            id: id.clone(),
            origin,
            args: request.args,
            checkout,
            max_launches: request.max_launches,
            timeout: request.timeout,
            give_up: request.give_up,
            skip_capacity: request.skip_capacity,
            starter,
            depth,
            check_loads: request.inline,
        },
    )?;
    if request.inline {
        engine::advance(state, &room, &id)?;
        deliver(state, &id);
    } else {
        wake(state, &id);
    }
    Ok(Some(id))
}

/// The agent this process runs under, by its kind and launch id, and the depth a run it starts
/// sits at: one past the run its automation stamp names, which a step's agent and every peer or
/// child it launches carry, else zero.
fn calling_agent(
    store: &Store,
) -> Result<(crate::ids::AgentKind, crate::ids::AgentSessionId, u32)> {
    let snapshot = store.snapshot()?;
    let agent = crate::harness::ancestry::resolve_calling_agent(&snapshot.agents)?;
    let launch = agent
        .launch_id
        .clone()
        .ok_or_else(|| anyhow!("the calling agent has no launch id, so a run cannot name it"))?;
    let depth = agent
        .automation
        .as_ref()
        .map_or(0, crate::agents::Automation::workflow_depth);
    Ok((agent.kind.clone(), launch, depth))
}

fn room(state: &StatePaths, id: &WorkflowRunId) -> Rc<dyn Room> {
    Rc::new(WorkflowRoom::new(state, id))
}

/// The script a shell loop task's fire runs: its one command, under the task's timeout.
const TASK_COMMAND: &str = include_str!("task_command.js");

/// Start the run of a shell loop task's fire, which `start` names: the built-in script of its
/// one command, in its checkout, then wake it.
pub fn start_task_command(
    start: &crate::harness::schedule::shell_task::TaskCommand,
) -> Result<WorkflowRunId> {
    let id = WorkflowRunId::new();
    engine::create(
        &start.state,
        &room(&start.state, &id),
        engine::Start {
            id: id.clone(),
            origin: Origin::Script(TASK_COMMAND.to_owned()),
            args: Some(serde_json::json!({
                "command": start.command,
                "timeout": start.timeout,
            })),
            checkout: start.checkout.clone(),
            max_launches: None,
            timeout: None,
            give_up: None,
            skip_capacity: false,
            starter: start.starter.clone(),
            depth: 0,
            check_loads: false,
        },
    )?;
    wake(&start.state, &id);
    Ok(id)
}

/// Advance the run `id` in this process.
pub fn advance(state: &StatePaths, id: &WorkflowRunId) -> Result<()> {
    engine::advance(state, &room(state, id), id)?;
    deliver(state, id);
    Ok(())
}

/// Deliver the report the run `id` owes its starter once it has ended: an agent's notice, or
/// its loop task's row. A report that does not land stays owed, and the tick wakes the run again.
fn deliver(state: &StatePaths, id: &WorkflowRunId) {
    if let Err(error) = try_deliver(state, id) {
        tracing::warn!(run = %id, error = %format!("{error:#}"), "the workflow run's report did not land");
    }
}

fn try_deliver(state: &StatePaths, id: &WorkflowRunId) -> Result<()> {
    let Some(record) = crate::store::workflow_run::load(&state.workflow_run(id))? else {
        return Ok(());
    };
    if !(record.report && record.ended.is_some()) {
        return Ok(());
    }
    match &record.starter {
        Starter::Hand => Ok(()),
        Starter::Agent { .. } => {
            super::workflow_host::report(state, &record)?;
            let guard = crate::disk::lock::WorkspaceLock::acquire(&state.workspace_lock)?;
            engine::strike_report(state, id, &guard).map(drop)
        }
        Starter::Task { .. } => crate::harness::schedule::run_log::collect_script_run(state, id),
    }
}

/// Wake the run `id`: spawn its pass process, detached.
pub fn wake(state: &StatePaths, id: &WorkflowRunId) {
    crate::harness::run::wake_workflow_run(state, id);
}

/// End the run `id` canceled, and stop its work, in this process.
pub fn cancel(state: &StatePaths, id: &WorkflowRunId) -> Result<()> {
    engine::cancel(state, &room(state, id), id)?;
    deliver(state, id);
    Ok(())
}

/// Run the ended run `id` again from the first call that must run, in this process.
pub fn resume(
    state: &StatePaths,
    id: &WorkflowRunId,
    timeout: Option<&str>,
    max_launches: Option<u32>,
) -> Result<()> {
    engine::resume(state, &room(state, id), id, timeout, max_launches)?;
    deliver(state, id);
    Ok(())
}

/// The body of the command host started for step `step` of run `id` at `attempt`.
pub fn host(state: &StatePaths, id: &WorkflowRunId, step: u64, attempt: u32) -> Result<()> {
    engine::host(state, &room(state, id), id, step, attempt)?;
    deliver(state, id);
    Ok(())
}

/// The first open agent or team step of `record` whose agent asks or awaits the user.
pub fn waiting_on_user(store: &Store, record: &Record) -> Option<u64> {
    let snapshot = store.snapshot_cached().ok()?;
    let runs = crate::harness::run::list(store.paths()).ok()?;
    let agents = crate::store::workflow_run::StepAgents::new(&runs, &snapshot.agents);
    crate::store::workflow_run::waits_on_user(record, &agents)
}

/// The RimZ-owned worktree `-w <name>` names, created from the configured base when missing,
/// as an agent launch's `-w` creates it: in the room's repository, or after the caller confirms
/// the current one, and stamped with the loop fire the run starts under. `None` when the caller
/// declined another repository or a checkout RimZ does not own.
fn named_checkout(
    workspace: &ResolvedWorkspace,
    store: &Store,
    machine: &MachineConfig,
    name: &str,
    fire: Option<&crate::ids::FireId>,
    interaction: &mut dyn Interaction,
) -> Result<Option<PathBuf>> {
    if !super::checkout::confirm_cross_repo_worktree(workspace, interaction)? {
        return Ok(None);
    }
    let projection = store.runtime_projection(crate::RuntimeScope::Audit)?;
    crate::harness::lanes::admit_launch_worktree_name(
        workspace,
        &machine.agents.worktree,
        &projection.agents,
        Some(name),
    )?;
    let Some(checkout) = super::checkout::resolve_launch_checkout(
        workspace,
        machine,
        Some(name),
        None,
        crate::worktree::LaunchBase::Configured,
        interaction,
    )?
    else {
        return Ok(None);
    };
    if let (Some(fire), Some(_)) = (fire, &checkout.created)
        && let Err(error) = crate::worktree::stamp_loop_fire(&checkout.cwd, fire)
    {
        tracing::warn!(
            %fire,
            %error,
            path = %checkout.cwd.display(),
            "the run's tree carries no fire stamp"
        );
    }
    Ok(Some(checkout.cwd))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwritable_home_adds_the_sandbox_remedy_only_for_a_read_only_filesystem() {
        for action in ["started", "resumed", "canceled"] {
            for kind in [
                std::io::ErrorKind::ReadOnlyFilesystem,
                std::io::ErrorKind::PermissionDenied,
            ] {
                let error = crate::disk::lock::LockErr::Open {
                    path: "rimz-home/loops/throttle.lock".into(),
                    source: std::io::Error::from(kind),
                };
                let report = format!("{:#}", unwritable_home(error, action));
                assert!(
                    report.contains(&format!("nothing was {action}: ")),
                    "{report}"
                );
                assert!(report.contains("throttle.lock"), "{report}");
                let read_only = kind == std::io::ErrorKind::ReadOnlyFilesystem;
                for text in [
                    "this command cannot write the RimZ home",
                    "Run `rimz workflow …` as its own command",
                ] {
                    assert_eq!(report.contains(text), read_only, "{report}");
                }
                assert_eq!(
                    report.contains("the detached workflow engine needs this lock"),
                    !read_only,
                    "{report}"
                );
            }
        }
    }
}
