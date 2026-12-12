//! The one way into a script's run for the CLI, the MCP tools, and the loop runner: start (the
//! lookup, the refusals a start owes, then the run's creation), advance inline, wake by spawning
//! the pass process, cancel, resume, and the command host. Warnings come back as values, so each
//! caller presents them its own way.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

use super::Interaction;
use super::workflow_host::WorkflowRoom;
use crate::config::MachineConfig;
use crate::disk::paths;
use crate::harness::workflow_run::{self as engine, Room};
use crate::ids::WorkflowRunId;
use crate::store::workflow_run::{Origin, Record, Starter};
use crate::{ResolvedWorkspace, StatePaths, Store};

/// The refusal for a name no installed workflow holds.
pub fn not_deployed(name: &Path) -> String {
    let home = paths::workflows_dir_under(&paths::agents_home());
    format!(
        "{}: no workflow of that name in .rimz/workflows/, {}, or an installed pack",
        name.display(),
        home.display()
    )
}

/// The refusal for a repository workflow held by project trust when neither the home nor a pack
/// provides a fallback of the same name.
fn held_refusal(name: &str, state: crate::trust::TrustState) -> String {
    format!(
        "{}: repository workflow is held (project trust is {}); {}",
        crate::packs::one_line(name),
        state.as_str(),
        crate::trust::blocked_fix(state),
    )
}

/// Single-line error for a held repository-only workflow row in `rimz workflow catalog`.
fn held_catalog_error(state: crate::trust::TrustState) -> String {
    format!(
        "repository workflow is held (project trust is {}); {}",
        state.as_str(),
        crate::trust::blocked_fix(state).replace('\n', "; "),
    )
}

enum FallbackSource {
    Home,
    Pack(crate::packs::PackName),
}

struct ResolvedName {
    dir: PathBuf,
    from_repo: bool,
    held_repo: Option<(crate::trust::TrustState, FallbackSource)>,
}

fn held_fallback_notice(
    name: &str,
    state: crate::trust::TrustState,
    source: &FallbackSource,
) -> String {
    let name = crate::packs::one_line(name);
    let copy = match source {
        FallbackSource::Home => "the home copy".to_owned(),
        FallbackSource::Pack(pack) => {
            format!(
                "the copy from pack `{}`",
                crate::packs::one_line(pack.as_str())
            )
        }
    };
    format!(
        "warning: repository workflow `{name}` is held (project trust is {}); using {copy} \
         instead (`rimz trust` to review, `rimz trust grant` to approve)",
        state.as_str(),
    )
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

fn load_installed(agents_home: &Path) -> Result<crate::packs::InstalledWorkflows> {
    crate::packs::InstalledWorkflows::load(agents_home).map_err(|error| {
        anyhow!(
            "reading {}: {error}",
            paths::workflows_dir_under(agents_home).display()
        )
    })
}

fn resolve_installed_name(name: &str, project_root: &Path) -> Result<Option<ResolvedName>> {
    resolve_installed_name_with_roots(
        name,
        project_root,
        &paths::rimz_home(),
        &paths::agents_home(),
    )
}

fn resolve_installed_name_with_roots(
    name: &str,
    project_root: &Path,
    config_root: &Path,
    agents_home: &Path,
) -> Result<Option<ResolvedName>> {
    let repo = crate::trust::repo_workflows_with_roots(project_root, config_root)?;
    let refused_link = repo.refused.get(name);
    if repo.state == crate::trust::TrustState::Trusted {
        if let Some(reason) = refused_link {
            bail!("{}: {reason}", crate::packs::one_line(name));
        }
        if let Some(dir) = repo.folders.get(name) {
            return Ok(Some(ResolvedName {
                dir: dir.clone(),
                from_repo: true,
                held_repo: None,
            }));
        }
    }
    let held_state = if repo.folders.contains_key(name)
        || (refused_link.is_some()
            && matches!(
                repo.state,
                crate::trust::TrustState::Untrusted | crate::trust::TrustState::Stale
            )) {
        Some(repo.state)
    } else {
        None
    };
    let installed = load_installed(agents_home)?;
    let found = installed
        .find(name)
        .map_err(|conflict| anyhow!("{conflict}"))?;
    match (found, held_state, refused_link) {
        (Some(dir), Some(state), _) => {
            let source = installed
                .entries()
                .find(|(entry_name, ..)| *entry_name == name)
                .and_then(|(_, resolution, _)| match resolution {
                    crate::packs::ClaimResolution::Home(_) => Some(FallbackSource::Home),
                    crate::packs::ClaimResolution::Pack(claim) => {
                        Some(FallbackSource::Pack(claim.pack.clone()))
                    }
                    crate::packs::ClaimResolution::Conflict { .. } => None,
                })
                .unwrap_or(FallbackSource::Home);
            Ok(Some(ResolvedName {
                dir: dir.to_owned(),
                from_repo: false,
                held_repo: Some((state, source)),
            }))
        }
        (Some(dir), None, _) => Ok(Some(ResolvedName {
            dir: dir.to_owned(),
            from_repo: false,
            held_repo: None,
        })),
        (None, _, Some(reason)) => bail!("{}: {reason}", crate::packs::one_line(name)),
        (None, Some(state), None) => bail!("{}", held_refusal(name, state)),
        (None, None, None) => {
            if let Some(reason) = &repo.refused_dir {
                bail!("{}: {reason}", crate::packs::one_line(name));
            }
            Ok(None)
        }
    }
}

/// The directory an installed workflow `name` resolves to at `project_root`: a trusted
/// repository copy first, then the RimZ home's, then an installed pack's, whatever format it
/// holds; refuses when a held repository copy has no fallback, and returns `None` when nothing
/// claims the name.
pub fn installed_dir(name: &str, project_root: &Path) -> Result<Option<PathBuf>> {
    Ok(resolve_installed_name(name, project_root)?.map(|resolved| resolved.dir))
}

/// One installed workflow in the catalog, keyed by its folder name (the name `rimz workflow run`
/// takes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CatalogEntry {
    pub name: String,
    #[serde(flatten)]
    pub origin: CatalogOrigin,
    /// When a repository copy of this workflow exists under an `untrusted` or `stale` project,
    /// that trust state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_held: Option<crate::trust::TrustState>,
    #[serde(flatten)]
    pub status: CatalogStatus,
}

/// Where an installed workflow's name was claimed.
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

/// Metadata parsed from `workflow.js`, or why this catalog entry could not be read.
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

fn machine_catalog_row(
    resolution: &crate::packs::ClaimResolution,
    overrides: &[&crate::packs::PackName],
) -> (CatalogOrigin, CatalogStatus) {
    match resolution {
        crate::packs::ClaimResolution::Home(dir) => (
            CatalogOrigin::Home {
                overrides: overrides.iter().map(|pack| (*pack).clone()).collect(),
            },
            read_catalog_status(dir),
        ),
        crate::packs::ClaimResolution::Pack(claim) => (
            CatalogOrigin::Pack {
                pack: claim.pack.clone(),
            },
            read_catalog_status(&claim.path),
        ),
        crate::packs::ClaimResolution::Conflict { claims, message } => (
            CatalogOrigin::Conflict {
                packs: claims.iter().map(|claim| claim.pack.clone()).collect(),
            },
            CatalogStatus::Error {
                error: message.clone(),
            },
        ),
    }
}

/// Every workflow name in the installed set at `project_root` (repository, home, and installed
/// packs), in name order, with its origin, held state, and parsed `meta` (or why its script or
/// claim could not be read). Runs no script, and never reads a held repository copy's script.
pub fn catalog(project_root: &Path) -> Result<Vec<CatalogEntry>> {
    catalog_with_roots(project_root, &paths::rimz_home(), &paths::agents_home())
}

fn catalog_with_roots(
    project_root: &Path,
    config_root: &Path,
    agents_home: &Path,
) -> Result<Vec<CatalogEntry>> {
    let repo = crate::trust::repo_workflows_with_roots(project_root, config_root)?;
    let installed = load_installed(agents_home)?;
    let machine: BTreeMap<&str, (&crate::packs::ClaimResolution, Vec<&crate::packs::PackName>)> =
        installed
            .entries()
            .map(|(name, resolution, overrides)| (name, (resolution, overrides)))
            .collect();
    let names: BTreeSet<&str> = machine
        .keys()
        .copied()
        .chain(repo.folders.keys().map(String::as_str))
        .chain(repo.refused.keys().map(String::as_str))
        .collect();
    let repo_overrides =
        |machine_entry: Option<&(&crate::packs::ClaimResolution, Vec<&crate::packs::PackName>)>| {
            match machine_entry {
                None => (false, Vec::new()),
                Some((crate::packs::ClaimResolution::Home(_), pack_overrides)) => (
                    true,
                    pack_overrides.iter().map(|pack| (*pack).clone()).collect(),
                ),
                Some((crate::packs::ClaimResolution::Pack(claim), _)) => {
                    (false, vec![claim.pack.clone()])
                }
                Some((crate::packs::ClaimResolution::Conflict { claims, .. }, _)) => {
                    let mut packs: Vec<_> = claims.iter().map(|claim| claim.pack.clone()).collect();
                    packs.sort();
                    packs.dedup();
                    (false, packs)
                }
            }
        };
    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        let refused_reason = repo.refused.get(name);
        let repo_dir = repo.folders.get(name);
        let machine_entry = machine.get(name);
        let (origin, repo_held, status) = match (refused_reason, repo_dir, machine_entry) {
            (Some(reason), _, machine_entry) if repo.state == crate::trust::TrustState::Trusted => {
                let (overrides_home, overrides) = repo_overrides(machine_entry);
                (
                    CatalogOrigin::Repo {
                        overrides_home,
                        overrides,
                    },
                    None,
                    CatalogStatus::Error {
                        error: reason.clone(),
                    },
                )
            }
            (Some(_), _, Some((resolution, overrides))) => {
                let (origin, status) = machine_catalog_row(resolution, overrides);
                let held = matches!(
                    repo.state,
                    crate::trust::TrustState::Untrusted | crate::trust::TrustState::Stale
                )
                .then_some(repo.state);
                (origin, held, status)
            }
            (Some(reason), _, None) => (
                CatalogOrigin::Repo {
                    overrides_home: false,
                    overrides: Vec::new(),
                },
                None,
                CatalogStatus::Error {
                    error: reason.clone(),
                },
            ),
            (None, Some(dir), machine_entry) if repo.state == crate::trust::TrustState::Trusted => {
                let (overrides_home, overrides) = repo_overrides(machine_entry);
                (
                    CatalogOrigin::Repo {
                        overrides_home,
                        overrides,
                    },
                    None,
                    read_catalog_status(dir),
                )
            }
            (None, Some(_), Some((resolution, overrides))) => {
                let (origin, status) = machine_catalog_row(resolution, overrides);
                (origin, Some(repo.state), status)
            }
            (None, Some(_), None) => (
                CatalogOrigin::Repo {
                    overrides_home: false,
                    overrides: Vec::new(),
                },
                Some(repo.state),
                CatalogStatus::Error {
                    error: held_catalog_error(repo.state),
                },
            ),
            (None, None, Some((resolution, overrides))) => {
                let (origin, status) = machine_catalog_row(resolution, overrides);
                (origin, None, status)
            }
            (None, None, None) => unreachable!("names is the union of repo and machine keys"),
        };
        rows.push(CatalogEntry {
            name: name.to_owned(),
            origin,
            repo_held,
            status,
        });
    }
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

/// The directory of the installed script workflow `name` at `project_root`, plus whether it
/// resolved to a repository workflow folder: one an installed name resolves to that holds a
/// `workflow.js`.
pub(super) fn installed_with_origin(
    name: &str,
    project_root: &Path,
) -> Result<Option<(PathBuf, bool)>> {
    Ok(resolve_installed_name(name, project_root)?
        .filter(|resolved| crate::packs::require_script(&resolved.dir).is_ok())
        .map(|resolved| (resolved.dir, resolved.from_repo)))
}

pub fn replay_reader(
    base: Option<PathBuf>,
    project_root: PathBuf,
) -> Rc<crate::harness::workflow_script::Reader> {
    engine::replay_reader(base, move |name| {
        installed_with_origin(name, &project_root).map_err(|error| format!("{error:#}"))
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

/// The bare installed workflow name when `target` is a single normal path component (so a trailing
/// separator such as `ship/` normalizes away).
fn installed_name(target: &Path) -> Option<&str> {
    let mut components = target.components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => name.to_str(),
        _ => None,
    }
}

/// Check `args` against the installed workflow `name`'s `meta.args` schema at `project_root`
/// without running QuickJS, for booking-time checks (`schedule` and `rimz loop add --workflow`).
pub fn check_installed_args(name: &str, args: Option<&Value>, project_root: &Path) -> Result<()> {
    let target = Path::new(name);
    let lookup = installed_name(target).ok_or_else(|| anyhow!("{}", not_deployed(target)))?;
    let dir =
        installed_dir(lookup, project_root)?.ok_or_else(|| anyhow!("{}", not_deployed(target)))?;
    let meta = read_dir_meta(&dir)?;
    if let Some(refusal) = meta.args_refusal(args) {
        bail!("{refusal}");
    }
    Ok(())
}

/// Where a target leads at `project_root`: a target of one bare path component is an installed
/// name, and any other the directory or script file it spells. Returns any held-fallback warning
/// when an installed name resolves past an `untrusted` or `stale` repository copy.
pub fn resolve_target(target: &Path, project_root: &Path) -> Result<(Origin, Option<String>)> {
    if let Some(name) = installed_name(target) {
        let resolved = resolve_installed_name(name, project_root)?
            .ok_or_else(|| anyhow!("{}", not_deployed(target)))?;
        require_script(&resolved.dir)?;
        let warning = resolved
            .held_repo
            .as_ref()
            .map(|(state, source)| held_fallback_notice(name, *state, source));
        return Ok((Origin::Name(name.to_owned()), warning));
    }
    let mapped = crate::sandbox::map_caller_path(target);
    if mapped.is_dir() {
        require_script(&mapped)?;
    }
    Ok((
        Origin::Path(crate::utils::env::absolute_path(&mapped)?),
        None,
    ))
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
            (parent.starter, depth, Some(run))
        }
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
    let (origin, held_warning) = resolve_target(request.target, &request.workspace.project_root)?;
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
    if let Some(warning) = held_warning.as_deref() {
        interaction.notice(super::Notice::Warning(warning))?;
    }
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
        )
        .expect("home workflow resolves while repo workflow file is unreadable")
        .expect("home_only exists");
        assert!(!resolved_home.from_repo);
        assert!(resolved_home.held_repo.is_none());

        let fallback_ship =
            resolve_installed_name_with_roots("ship", project.path(), home.path(), home.path())
                .expect("home fallback resolves while repo is stale")
                .expect("home ship exists");
        assert!(!fallback_ship.from_repo);
        assert!(matches!(
            fallback_ship.held_repo,
            Some((crate::trust::TrustState::Stale, FallbackSource::Home))
        ));

        crate::trust::grant_with_roots(project.path(), home.path()).unwrap();

        let err =
            resolve_installed_name_with_roots("ship", project.path(), home.path(), home.path())
                .err()
                .expect("withheld workflow must refuse by name once re-granted");
        let err_text = err.to_string();
        assert!(
            err_text.contains("ship") && err_text.contains(&repo_ship_dir.display().to_string()),
            "{err_text}"
        );

        let resolved_sibling =
            resolve_installed_name_with_roots("sibling", project.path(), home.path(), home.path())
                .expect("sibling repo workflow resolves once re-granted")
                .expect("sibling exists");
        assert!(resolved_sibling.from_repo);
        assert_eq!(resolved_sibling.dir, repo_sibling_dir);

        let entries =
            catalog_with_roots(project.path(), home.path(), home.path()).expect("catalog loads");
        let ship_row = entries
            .iter()
            .find(|entry| entry.name == "ship")
            .expect("ship catalog row");
        assert!(matches!(ship_row.origin, CatalogOrigin::Repo { .. }));
        assert!(matches!(
            &ship_row.status,
            CatalogStatus::Error { error } if error.contains(&repo_ship_dir.display().to_string())
        ));
        let sibling_row = entries
            .iter()
            .find(|entry| entry.name == "sibling")
            .expect("sibling catalog row");
        assert!(matches!(sibling_row.origin, CatalogOrigin::Repo { .. }));
        assert!(
            matches!(sibling_row.status, CatalogStatus::Loaded { .. }),
            "{sibling_row:?}"
        );
    }
}
