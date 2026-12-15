//! The one way into a script's run for the CLI, the MCP tools, and the loop runner: start (the
//! lookup, the refusals a start owes, then the run's creation), advance inline, wake by spawning
//! the pass process, cancel, resume, and the command host. Warnings come back as values, so each
//! caller presents them its own way.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

use super::Interaction;
use super::workflow_host::WorkflowRoom;
use crate::config::MachineConfig;
use crate::disk::paths;
use crate::harness::workflow_precedence::{
    InstalledWorkflowCatalog, ResolvedWorkflow, WorkflowCatalogItem, WorkflowOrigin,
};
use crate::harness::workflow_run::{self as engine, Room};
use crate::ids::WorkflowRunId;
use crate::store::workflow_run::{Origin, Record, Starter};
use crate::{ResolvedWorkspace, StatePaths, Store};

/// The refusal for a name no installed workflow holds.
pub fn not_deployed(name: &Path) -> String {
    not_deployed_with_repo(name, true)
}

fn not_deployed_with_repo(name: &Path, allow_repo: bool) -> String {
    let home = paths::workflows_dir_under(&paths::agents_home());
    if allow_repo {
        format!(
            "{}: no workflow of that name in .rimz/workflows/, {}, or an installed pack",
            name.display(),
            home.display()
        )
    } else {
        format!(
            "{}: no workflow of that name in {} or an installed pack",
            name.display(),
            home.display()
        )
    }
}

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

fn resolve_installed_name(name: &str, project_root: &Path) -> Result<Option<ResolvedWorkflow>> {
    resolve_installed_name_with_roots(
        name,
        project_root,
        &paths::rimz_home(),
        &paths::agents_home(),
        true,
    )
}

fn resolve_installed_name_with_roots(
    name: &str,
    project_root: &Path,
    config_root: &Path,
    agents_home: &Path,
    allow_repo: bool,
) -> Result<Option<ResolvedWorkflow>> {
    if !allow_repo {
        return Ok(InstalledWorkflowCatalog::resolve_machine(
            agents_home,
            name,
        )?);
    }
    let catalog =
        InstalledWorkflowCatalog::load_with_roots(project_root, config_root, agents_home)?;
    Ok(catalog.resolve(name)?)
}

pub fn installed_dir(name: &str, project_root: &Path) -> Result<Option<PathBuf>> {
    Ok(resolve_installed_name(name, project_root)?.map(|resolved| resolved.dir))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CatalogEntry {
    pub name: String,
    #[serde(flatten)]
    pub origin: CatalogOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_held: Option<crate::trust::ItemState>,
    #[serde(flatten)]
    pub status: CatalogStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub enum CatalogOrigin {
    Repo {
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        overrides_home: bool,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        overrides: Vec<crate::packs::PackName>,
    },
    Home {
        #[serde(skip_serializing_if = "Vec::is_empty")]
        overrides: Vec<crate::packs::PackName>,
    },
    Pack {
        pack: crate::packs::PackName,
    },
    Conflict {
        packs: Vec<crate::packs::PackName>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum CatalogStatus {
    Loaded {
        description: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        args: Option<String>,
    },
    Error {
        error: String,
    },
}

pub fn catalog(project_root: &Path) -> Result<Vec<CatalogEntry>> {
    catalog_with_roots(project_root, &paths::rimz_home(), &paths::agents_home())
}

fn catalog_with_roots(
    project_root: &Path,
    config_root: &Path,
    agents_home: &Path,
) -> Result<Vec<CatalogEntry>> {
    let catalog =
        InstalledWorkflowCatalog::load_with_roots(project_root, config_root, agents_home)?;
    let rows = catalog
        .entries()
        .into_iter()
        .map(|item| match item {
            WorkflowCatalogItem::Resolved(resolved) => {
                let origin = match resolved.origin {
                    WorkflowOrigin::Repo {
                        overrides_home,
                        overrides,
                    } => CatalogOrigin::Repo {
                        overrides_home,
                        overrides,
                    },
                    WorkflowOrigin::Home { overrides } => CatalogOrigin::Home { overrides },
                    WorkflowOrigin::Pack(pack) => CatalogOrigin::Pack { pack },
                };
                CatalogEntry {
                    name: resolved.name,
                    origin,
                    repo_held: None,
                    status: read_catalog_status(&resolved.dir),
                }
            }
            WorkflowCatalogItem::Held {
                name,
                overrides_home,
                overrides,
                refusal,
            } => CatalogEntry {
                name,
                origin: CatalogOrigin::Repo {
                    overrides_home,
                    overrides,
                },
                repo_held: Some(refusal.state()),
                status: CatalogStatus::Error {
                    error: refusal.to_string(),
                },
            },
            WorkflowCatalogItem::Refused {
                name,
                overrides_home,
                overrides,
                reason,
            } => CatalogEntry {
                name,
                origin: CatalogOrigin::Repo {
                    overrides_home,
                    overrides,
                },
                repo_held: None,
                status: CatalogStatus::Error { error: reason },
            },
            WorkflowCatalogItem::Conflict {
                name,
                packs,
                message,
            } => CatalogEntry {
                name,
                origin: CatalogOrigin::Conflict { packs },
                repo_held: None,
                status: CatalogStatus::Error { error: message },
            },
        })
        .collect();
    Ok(rows)
}

fn read_catalog_status(dir: &Path) -> CatalogStatus {
    match read_dir_meta(dir) {
        Ok(meta) => CatalogStatus::Loaded {
            description: meta.description,
            args: meta.args.as_ref().map(|schema| schema.as_str().to_owned()),
        },
        Err(error) => CatalogStatus::Error {
            error: format!("{error:#}"),
        },
    }
}

fn read_dir_meta(dir: &Path) -> Result<crate::harness::workflow_script::Meta> {
    let script = require_script(dir)?;
    let text = std::fs::read_to_string(&script)
        .with_context(|| format!("reading {}", script.display()))?;
    crate::harness::workflow_script::Meta::parse(&text)
        .map_err(|error| anyhow!("the workflow's script does not load: {error}"))
}

fn installed_with_origin_with_roots(
    name: &str,
    project_root: &Path,
    config_root: &Path,
    agents_home: &Path,
    allow_repo: bool,
) -> Result<Option<(PathBuf, bool)>> {
    let Some(resolved) = resolve_installed_name_with_roots(
        name,
        project_root,
        config_root,
        agents_home,
        allow_repo,
    )?
    else {
        return Ok(None);
    };
    match crate::packs::find_script(&resolved.dir) {
        Ok(Some(_)) => Ok(Some((resolved.dir, resolved.origin.is_repo()))),
        Ok(None) => Ok(None),
        Err(reason) => Err(anyhow!("{reason}")),
    }
}

pub(super) fn installed_with_origin(
    name: &str,
    project_root: &Path,
    allow_repo: bool,
) -> Result<Option<(PathBuf, bool)>> {
    installed_with_origin_with_roots(
        name,
        project_root,
        &paths::rimz_home(),
        &paths::agents_home(),
        allow_repo,
    )
}

fn path_in_tree(candidate: &Path, dir: &Path) -> bool {
    let lexical_candidate = crate::utils::env::absolute_path(candidate)
        .map(|abs| crate::utils::path::normalize_path_lexical(&abs));
    let lexical_dir = crate::utils::env::absolute_path(dir)
        .map(|abs| crate::utils::path::normalize_path_lexical(&abs));
    if let (Ok(candidate), Ok(dir)) = (lexical_candidate, lexical_dir)
        && candidate
            .strip_prefix(&dir)
            .is_ok_and(|rel| !rel.as_os_str().is_empty())
    {
        return true;
    }
    if let (Ok(candidate), Ok(dir)) = (candidate.canonicalize(), dir.canonicalize())
        && candidate
            .strip_prefix(&dir)
            .is_ok_and(|rel| !rel.as_os_str().is_empty())
    {
        return true;
    }
    false
}

fn try_root_tier_with_home(path: &Path, agents_home: &Path) -> crate::agents::WorkflowTier {
    if path_in_tree(path, &paths::workflows_dir_under(agents_home)) {
        return crate::agents::WorkflowTier::Machine;
    }
    for pack in crate::packs::resolve(agents_home).packs {
        if path_in_tree(path, &paths::workflows_dir_under(&pack.root)) {
            return crate::agents::WorkflowTier::Machine;
        }
    }
    crate::agents::WorkflowTier::Doorway
}

pub fn try_root_tier(path: &Path) -> crate::agents::WorkflowTier {
    try_root_tier_with_home(path, &paths::agents_home())
}

pub fn replay_reader(
    base: Option<PathBuf>,
    project_root: PathBuf,
    root_tier: crate::agents::WorkflowTier,
) -> Rc<crate::harness::workflow_script::Reader> {
    engine::replay_reader(base, root_tier, move |name, allow_repo| {
        installed_with_origin(name, &project_root, allow_repo).map_err(|error| format!("{error:#}"))
    })
}

/// The script of the workflow directory `dir`, refused with the sentence of a table-format one
/// when it holds none.
pub fn require_script(dir: &Path) -> Result<PathBuf> {
    crate::packs::require_script(dir).map_err(|refusal| anyhow!("{refusal}"))
}

/// Refuses the workflow directory `dir` when it holds `agents/` or `subagents/` under a path
/// start (`installed_name` is `None`) or an unsafe installed name (`Some(name)`), with the
/// sentence a start meets.
pub fn refuse_embedded_trees(dir: &Path, installed_name: Option<&str>) -> Result<()> {
    crate::packs::refuse_embedded_trees(dir, installed_name).map_err(|refusal| anyhow!("{refusal}"))
}

/// Check `args` against the installed workflow `name`'s `meta.args` schema at `project_root`
/// without running QuickJS, for booking-time checks (`schedule` and `rimz loop add --workflow`).
pub fn check_installed_args(
    name: &str,
    args: Option<&Value>,
    project_root: &Path,
    allow_repo: bool,
) -> Result<()> {
    let target = Path::new(name);
    let lookup = crate::config::effective::installed_workflow_name(target)
        .ok_or_else(|| anyhow!("{}", not_deployed_with_repo(target, allow_repo)))?;
    let dir = resolve_installed_name_with_roots(
        lookup,
        project_root,
        &paths::rimz_home(),
        &paths::agents_home(),
        allow_repo,
    )?
    .map(|resolved| resolved.dir)
    .ok_or_else(|| anyhow!("{}", not_deployed_with_repo(target, allow_repo)))?;
    let meta = read_dir_meta(&dir)?;
    if let Some(refusal) = meta.args_refusal(args) {
        bail!("{refusal}");
    }
    Ok(())
}

pub fn resolve_target(target: &Path, project_root: &Path) -> Result<Origin> {
    resolve_target_with_repo(target, project_root, true)
}

fn resolve_target_with_repo(
    target: &Path,
    project_root: &Path,
    allow_repo: bool,
) -> Result<Origin> {
    if let Some(name) = crate::config::effective::installed_workflow_name(target) {
        let resolved = resolve_installed_name_with_roots(
            name,
            project_root,
            &paths::rimz_home(),
            &paths::agents_home(),
            allow_repo,
        )?
        .ok_or_else(|| anyhow!("{}", not_deployed_with_repo(target, allow_repo)))?;
        require_script(&resolved.dir)?;
        return Ok(Origin::Name(name.to_owned()));
    }
    let mapped = crate::sandbox::map_caller_path(target);
    if mapped.is_dir() {
        require_script(&mapped)?;
    }
    Ok(Origin::Path(crate::utils::env::absolute_path(&mapped)?))
}

/// Who starts a run, as its caller resolved it.
pub enum StartBy {
    /// A person, from a shell.
    Hand,
    /// A step command of an existing workflow run: carries the calling run's starter at
    /// `depth + 1` and reports its ending to nobody.
    Run { run: WorkflowRunId },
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
        booked_tier: Option<crate::agents::WorkflowTier>,
    },
}

/// One start of a script's run.
pub struct StartRequest<'a> {
    pub target: &'a Path,
    pub args: Option<Value>,
    pub worktree: Option<&'a str>,
    /// How a refusal names `worktree` to this caller: the command's flag or the tool's argument.
    pub worktree_arg: &'a str,
    /// Explicit checkout root for the run; mutually exclusive with `worktree`.
    pub checkout: Option<&'a Path>,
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
    let (starter, depth, parent_run) = match request.by {
        StartBy::Hand => (Starter::Hand, 0, None),
        StartBy::Run { run } => {
            let parent = calling_run(state, &run)?;
            let depth = parent.depth.saturating_add(1);
            let limit = u32::from(request.machine.agents.max_workflow_depth);
            if depth > limit {
                bail!(
                    "this run would sit {depth} deep, past [agents] max-workflow-depth = {limit}; \
                     nothing was started"
                );
            }
            let mut starter = parent.starter;
            if let Starter::Task { booked_tier, .. } = &mut starter {
                *booked_tier = None;
            }
            (starter, depth, Some(run))
        }
        StartBy::Task {
            task,
            fire,
            evidence,
            facts,
            manual,
            booked_by,
            on,
            booked_tier,
        } => (
            Starter::Task {
                task,
                fire,
                evidence,
                facts,
                manual,
                booked_by,
                on,
                booked_tier,
            },
            0,
            None,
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
                None,
            )
        }
    };
    let origin = resolve_target_with_repo(
        request.target,
        &request.workspace.project_root,
        starter.allows_repo(),
    )?;
    if !matches!(starter, Starter::Hand) && !matches!(origin, Origin::Name(_)) {
        let who = if matches!(starter, Starter::Task { .. }) {
            "a loop task"
        } else {
            "an agent"
        };
        bail!(
            "{}: {who} starts only a workflow in .rimz/workflows/, {}, or an installed pack, by \
             its name; run this directory from your own shell, or move it there or install its \
             pack",
            request.target.display(),
            paths::workflows_dir_under(&paths::agents_home()).display()
        );
    }
    refuse_unwritable_home("started")?;
    let checkout = match (request.worktree, request.checkout) {
        (Some(_), Some(_)) => bail!("give at most one of {} and `cwd`", request.worktree_arg),
        (Some(name), None) => {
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
        (None, Some(checkout)) => checkout.to_path_buf(),
        (None, None) => request.workspace.worktree_root.clone(),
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
            parent_run,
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

/// The calling run's record for a step command's `RIMZ_WORKFLOW_RUN`, read from `state` first and
/// then any other recorded room under RimZ home (so `--root B` from a step in room A still finds
/// its calling run in A). Fails fast when missing or unreadable so a step command never falls back
/// to a start by hand or an unstamped launch.
pub(super) fn calling_run(state: &StatePaths, run: &WorkflowRunId) -> Result<Record> {
    if let Some(record) = crate::store::workflow_run::load(&state.workflow_run(run))
        .with_context(|| format!("reading calling workflow run {run} from RIMZ_WORKFLOW_RUN"))?
    {
        return Ok(record);
    }
    for room in paths::recorded_rooms_under(&paths::rimz_home())? {
        if room.root == state.root {
            continue;
        }
        if let Some(record) = crate::store::workflow_run::load(&room.workflow_run(run))
            .with_context(|| format!("reading calling workflow run {run} from RIMZ_WORKFLOW_RUN"))?
        {
            return Ok(record);
        }
    }
    bail!("RIMZ_WORKFLOW_RUN names unknown workflow run {run}; nothing was started")
}

/// The agent this process runs under, by its kind and launch id, and the depth a run it starts
/// sits at: one past the run its automation stamp names, which a step's agent, an agent launched
/// from a `shell` step command, and every peer or child they launch carry, else zero.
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
pub(crate) fn start_task_command(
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
            parent_run: None,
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
        Starter::Task { .. } => crate::harness::schedule::run_log::collect_script_run(
            state,
            id,
            &mut super::task_fire::notify_loop_disabled,
        ),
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

/// Whether `resume` would admit `record` right now (ended other than done, with no launch or owed
/// command alive). Read-only; `resume` calls the same predicate.
pub fn can_resume(state: &StatePaths, record: &Record) -> bool {
    engine::can_resume(record, &WorkflowRoom::new(state, &record.id))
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
pub(super) fn waiting_on_user(store: &Store, record: &Record) -> Option<u64> {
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

    #[cfg(unix)]
    #[test]
    fn unreadable_repo_workflow_refuses_by_name_while_home_and_regranted_sibling_resolve() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let script = |name: &str, desc: &str| {
            format!(
                "export const meta = {{ name: {name:?}, description: {desc:?} }};\n\
                 export default async function () {{ return {name:?}; }}\n"
            )
        };

        let home_only_dir = home.path().join("workflows/home_only");
        let home_ship_dir = home.path().join("workflows/ship");
        std::fs::create_dir_all(&home_only_dir).unwrap();
        std::fs::create_dir_all(&home_ship_dir).unwrap();
        std::fs::write(
            home_only_dir.join("workflow.js"),
            script("home_only", "Home workflow"),
        )
        .unwrap();
        std::fs::write(
            home_ship_dir.join("workflow.js"),
            script("home_ship", "Home ship fallback"),
        )
        .unwrap();

        let repo_ship_dir = project.path().join(".rimz/workflows/ship");
        let repo_sibling_dir = project.path().join(".rimz/workflows/sibling");
        std::fs::create_dir_all(&repo_ship_dir).unwrap();
        std::fs::create_dir_all(&repo_sibling_dir).unwrap();
        let ship_script = repo_ship_dir.join("workflow.js");
        std::fs::write(&ship_script, script("repo_ship", "Repo ship")).unwrap();
        std::fs::write(
            repo_sibling_dir.join("workflow.js"),
            script("repo_sibling", "Repo sibling"),
        )
        .unwrap();

        crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

        std::fs::remove_file(&ship_script).unwrap();
        std::os::unix::fs::symlink("workflow.js", &ship_script).unwrap();

        let resolved_home = resolve_installed_name_with_roots(
            "home_only",
            project.path(),
            home.path(),
            home.path(),
            true,
        )
        .expect("home workflow resolves while repo workflow file is unreadable")
        .expect("home_only exists");
        assert!(!resolved_home.origin.is_repo());

        let err = resolve_installed_name_with_roots(
            "ship",
            project.path(),
            home.path(),
            home.path(),
            true,
        )
        .expect_err("unreadable repo workflow refuses immediately without stepping aside");
        let err_text = err.to_string();
        assert!(
            err_text.contains("workflow:ship")
                && err_text.contains("unreadable")
                && err_text.contains(&repo_ship_dir.display().to_string())
                && err_text.contains("rimz trust grant workflow:ship"),
            "{err_text}"
        );

        let resolved_sibling = resolve_installed_name_with_roots(
            "sibling",
            project.path(),
            home.path(),
            home.path(),
            true,
        )
        .expect("untouched granted sibling keeps resolving while ship is unreadable")
        .expect("sibling exists");
        assert!(resolved_sibling.origin.is_repo());
        assert_eq!(resolved_sibling.dir, repo_sibling_dir);

        crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

        let err = resolve_installed_name_with_roots(
            "ship",
            project.path(),
            home.path(),
            home.path(),
            true,
        )
        .expect_err("unreadable workflow still refuses by name after grant");
        let err_text = err.to_string();
        assert!(
            err_text.contains("ship") && err_text.contains(&repo_ship_dir.display().to_string()),
            "{err_text}"
        );

        let resolved_sibling = resolve_installed_name_with_roots(
            "sibling",
            project.path(),
            home.path(),
            home.path(),
            true,
        )
        .expect("sibling repo workflow resolves after grant")
        .expect("sibling exists");
        assert!(resolved_sibling.origin.is_repo());
        assert_eq!(resolved_sibling.dir, repo_sibling_dir);

        let entries =
            catalog_with_roots(project.path(), home.path(), home.path()).expect("catalog loads");
        let ship_row = entries
            .iter()
            .find(|entry| entry.name == "ship")
            .expect("ship catalog row");
        assert!(matches!(
            ship_row.origin,
            CatalogOrigin::Repo {
                overrides_home: true,
                ..
            }
        ));
        assert_eq!(
            ship_row.repo_held,
            Some(crate::trust::ItemState::Unreadable)
        );
        assert!(matches!(
            &ship_row.status,
            CatalogStatus::Error { error } if error.contains(&repo_ship_dir.display().to_string())
        ));
        let sibling_row = entries
            .iter()
            .find(|entry| entry.name == "sibling")
            .expect("sibling catalog row");
        assert!(matches!(sibling_row.origin, CatalogOrigin::Repo { .. }));
        assert_eq!(sibling_row.repo_held, None);
        assert!(
            matches!(sibling_row.status, CatalogStatus::Loaded { .. }),
            "{sibling_row:?}"
        );
    }

    #[test]
    fn try_root_tier_classifies_home_and_pack_workflows_as_machine_and_others_as_doorway() {
        use crate::agents::WorkflowTier;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let project = dir.path().join("project");
        let pack_src = dir.path().join("pack-src");
        std::fs::create_dir_all(home.join("workflows/outer/sub")).unwrap();
        std::fs::create_dir_all(project.join(".rimz/workflows/repo_wf")).unwrap();
        std::fs::create_dir_all(pack_src.join("crew/workflows/pack_wf")).unwrap();
        std::fs::write(
            pack_src.join("rimz-packs.toml"),
            "[[pack]]\nname = 'crew'\ndescription = 'crew'\npath = 'crew'\n",
        )
        .unwrap();
        std::fs::write(
            pack_src.join("crew/workflows/pack_wf/workflow.js"),
            "export default async function () { return 1 }\n",
        )
        .unwrap();
        crate::packs::install(&home, &pack_src).unwrap();

        let home_script = home.join("workflows/outer/workflow.js");
        let home_nested = home.join("workflows/outer/sub/helper.js");
        let repo_script = project.join(".rimz/workflows/repo_wf/workflow.js");
        let scratch = dir.path().join("scratch.js");
        std::fs::write(&home_script, "export default () => 1\n").unwrap();
        std::fs::write(&home_nested, "export default () => 2\n").unwrap();
        std::fs::write(&repo_script, "export default () => 3\n").unwrap();
        std::fs::write(&scratch, "export default () => 4\n").unwrap();

        let pack_root = crate::packs::resolve(&home)
            .packs
            .into_iter()
            .find(|pack| pack.name.as_str() == "crew")
            .unwrap()
            .root;
        let pack_script = pack_root.join("workflows/pack_wf/workflow.js");

        assert_eq!(
            try_root_tier_with_home(&home_script, &home),
            WorkflowTier::Machine
        );
        assert_eq!(
            try_root_tier_with_home(&home_nested, &home),
            WorkflowTier::Machine
        );
        assert_eq!(
            try_root_tier_with_home(&pack_script, &home),
            WorkflowTier::Machine
        );
        assert_eq!(
            try_root_tier_with_home(&home.join("workflows"), &home),
            WorkflowTier::Doorway
        );
        assert_eq!(
            try_root_tier_with_home(&repo_script, &home),
            WorkflowTier::Doorway
        );
        assert_eq!(
            try_root_tier_with_home(&scratch, &home),
            WorkflowTier::Doorway
        );

        #[cfg(unix)]
        {
            let dotfiles_wf = dir.path().join("dotfiles/linked_wf");
            std::fs::create_dir_all(&dotfiles_wf).unwrap();
            std::fs::write(dotfiles_wf.join("workflow.js"), "export default () => 5\n").unwrap();
            let linked = home.join("workflows/linked_wf");
            std::os::unix::fs::symlink(&dotfiles_wf, &linked).unwrap();
            assert_eq!(
                try_root_tier_with_home(&linked.join("workflow.js"), &home),
                WorkflowTier::Machine
            );
        }
    }

    #[test]
    fn machine_lookup_skips_repo_trust_scan() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let project = dir.path().join("project");
        std::fs::create_dir_all(home.join("workflows/ship")).unwrap();
        std::fs::create_dir_all(project.join(".rimz/workflows/ship")).unwrap();
        std::fs::write(
            home.join("workflows/ship/workflow.js"),
            "export default async function () { return 'home' }\n",
        )
        .unwrap();
        std::fs::write(
            project.join(".rimz/workflows/ship/workflow.js"),
            "export default async function () { return 'repo' }\n",
        )
        .unwrap();
        std::fs::write(home.join("trust"), "not a directory").unwrap();

        assert!(
            resolve_installed_name_with_roots("ship", &project, &home, &home, true).is_err(),
            "repo-allowed lookup must surface the broken trust store"
        );
        let machine = resolve_installed_name_with_roots("ship", &project, &home, &home, false)
            .expect("machine-tier lookup must skip repo trust scan")
            .expect("home ship workflow resolves");
        assert_eq!(machine.dir, home.join("workflows/ship"));
        assert!(!machine.origin.is_repo());
    }

    #[cfg(unix)]
    #[test]
    fn installed_with_origin_propagates_script_refusals_and_keeps_missing_none() {
        use std::os::unix::fs::symlink;

        let outer = tempfile::tempdir().unwrap();
        let home = outer.path().join("home");
        let project = outer.path().join("project");
        let outside_js = outer.path().join("outside.js");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(&outside_js, "export default () => 'outside';\n").unwrap();

        let escaping = home.join("workflows/home_escaping");
        std::fs::create_dir_all(&escaping).unwrap();
        symlink(&outside_js, escaping.join("workflow.js")).unwrap();

        let dangling = home.join("workflows/home_dangling");
        std::fs::create_dir_all(&dangling).unwrap();
        symlink("missing.js", dangling.join("workflow.js")).unwrap();

        let legacy = home.join("workflows/home_legacy");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("workflow.toml"), "name = 'legacy'\n").unwrap();

        let empty = home.join("workflows/home_empty");
        std::fs::create_dir_all(&empty).unwrap();

        let good = home.join("workflows/home_good");
        std::fs::create_dir_all(&good).unwrap();
        std::fs::write(good.join("workflow.js"), "export default () => 1;\n").unwrap();

        let actual: Vec<_> = [
            "home_escaping",
            "home_dangling",
            "home_legacy",
            "home_empty",
            "absent",
            "home_good",
        ]
        .into_iter()
        .map(|name| {
            let outcome = installed_with_origin_with_roots(name, &project, &home, &home, true)
                .map_err(|error| format!("{error:#}"));
            (name, outcome)
        })
        .collect();

        let expected = vec![
            (
                "home_escaping",
                Err(format!(
                    "{} links outside the workflow's directory",
                    escaping.join("workflow.js").display()
                )),
            ),
            (
                "home_dangling",
                Err(format!(
                    "{} links outside the workflow's directory",
                    dangling.join("workflow.js").display()
                )),
            ),
            (
                "home_legacy",
                Err(format!(
                    "{} is a table-format workflow, a format RimZ no longer runs; write its steps as a \
                     script in {} (`rimz workflow types` prints the globals a script calls)",
                    legacy.join("workflow.toml").display(),
                    legacy.join("workflow.js").display()
                )),
            ),
            ("home_empty", Ok(None)),
            ("absent", Ok(None)),
            ("home_good", Ok(Some((good, false)))),
        ];

        assert_eq!(actual, expected);
    }
}
