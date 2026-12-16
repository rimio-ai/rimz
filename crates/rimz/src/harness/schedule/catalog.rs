//! Loop task catalog, compiled runtime shapes, source precedence, and coordinated mutation.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use jiff::Timestamp;

use super::{
    ParsedTrigger, ScheduleErr, TaskAction, TaskActionErr, TaskShape,
    arming::{self, ArmState, Arming},
    config_edit, instances, strikes,
    task_record::{Binding, Scope},
    task_record_store,
};
use crate::Store;
use crate::config::effective::ProjectTasks;
use crate::config::{LoopConfig, MachineConfig, TaskEntry, Tasks, WorktreeConfig};
use crate::disk::paths::{RuntimePaths, StatePaths, rimz_home, workspaces_dir};
use crate::ids::TaskId;
use crate::trust::{HeldItemRefusal, ItemId, ItemKind};
use crate::workspace::WorkspaceResolver;

/// The state dir holding `project_root`'s instance tasks, minted when unborn.
fn instance_root(project_root: &Path) -> Result<PathBuf> {
    StatePaths::for_project_root(project_root)
        .map(|paths| paths.root)
        .with_context(|| format!("locating state for {}", project_root.display()))
}

pub fn workspace_instance_roots() -> BTreeSet<PathBuf> {
    let Ok(workspaces) = std::fs::read_dir(workspaces_dir()) else {
        return BTreeSet::new();
    };
    workspaces
        .flatten()
        .flat_map(|workspace| instances::load_from(&workspace.path()).0.into_values())
        .map(|entry| entry.resolved_root())
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskRootSet {
    pub active_roots: BTreeSet<PathBuf>,
    pub granted_project_roots: BTreeSet<PathBuf>,
}

pub fn discover_task_roots(strict_machine: bool) -> Result<TaskRootSet> {
    let machine = if strict_machine {
        TaskCatalog::load(None)?
    } else {
        TaskCatalog::load_lenient(None)
    };
    let mut active_roots = machine
        .visible()
        .values()
        .map(|task| task.entry().resolved_root())
        .collect::<BTreeSet<_>>();
    active_roots.extend(workspace_instance_roots());
    active_roots.extend(super::run_log::open_fire_roots());
    match workflow_roots() {
        Ok(workflow) => active_roots.extend(workflow),
        Err(error) => {
            tracing::warn!(%error, "loop task discovery could not enumerate workflow roots")
        }
    }
    let granted_project_roots: BTreeSet<PathBuf> = match crate::trust::granted_roots() {
        Ok(roots) => roots.into_iter().collect(),
        Err(err) => {
            tracing::warn!(error = %err, "loop task discovery could not enumerate granted project task roots");
            BTreeSet::new()
        }
    };
    for root in &granted_project_roots {
        if TaskCatalog::load_lenient(Some(root))
            .visible()
            .values()
            .any(|task| {
                task.source() == TaskSource::Project
                    && !task.is_held()
                    && task.entry().resolved_root() == root.as_path()
            })
        {
            active_roots.insert(root.clone());
        }
    }
    Ok(TaskRootSet {
        active_roots,
        granted_project_roots,
    })
}

fn workflow_roots() -> std::result::Result<BTreeSet<PathBuf>, crate::disk::paths::PathErr> {
    let mut roots = BTreeSet::new();
    for state in crate::disk::paths::recorded_rooms_under(&rimz_home())? {
        let Ok(runs) = crate::store::workflow_run::list(&state) else {
            continue;
        };
        if runs
            .iter()
            .any(crate::store::workflow_run::Record::needs_tick)
            && let Ok(workspace) = crate::workspace::record::read(&state.workspace_record)
        {
            roots.insert(workspace.project_root);
        }
    }
    Ok(roots)
}

/// A checkout path an armed loop task still needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreePin {
    pub name: String,
    pub path: PathBuf,
}

pub fn worktree_pins(
    name: &str,
    task: &LoadedTask,
    arming: Option<&Arming>,
    worktree_config: &WorktreeConfig,
    now: Timestamp,
) -> Vec<WorktreePin> {
    let entry = task.entry();
    if task.is_held()
        || matches!(
            ArmState::resolve(arming, task.source(), now),
            ArmState::Disabled(_)
        )
        || entry.deadline.is_some_and(|deadline| now >= deadline)
    {
        return Vec::new();
    }
    let root = entry.resolved_root();
    let mut paths = vec![root.clone()];
    if !entry.each_worktree {
        let dir = entry.run_dir();
        if dir != root {
            paths.push(dir);
        }
        if let Some(worktree) = entry.worktree.as_deref()
            && let Ok(path) = crate::worktree::worktree_path(&root, worktree_config, worktree)
        {
            let path = crate::utils::path::normalize_path_lexical(&path);
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
        .into_iter()
        .map(|path| WorktreePin {
            name: name.to_owned(),
            path,
        })
        .collect()
}

pub fn load_worktree_pins() -> Result<Vec<WorktreePin>> {
    let machine = MachineConfig::load_loop()?;
    let worktree_config = MachineConfig::load_lenient().agents.worktree.clone();
    pins_from_sources(
        &workspaces_dir(),
        &rimz_home(),
        machine.tasks,
        &arming::load()?,
        &worktree_config,
        Timestamp::now(),
    )
}

fn pins_from_sources(
    workspaces: &Path,
    config_root: &Path,
    machine: Tasks,
    arming: &BTreeMap<String, Arming>,
    worktree_config: &WorktreeConfig,
    now: Timestamp,
) -> Result<Vec<WorktreePin>> {
    let mut roots = BTreeMap::<PathBuf, (Tasks, Tasks, Option<ProjectTasks>)>::new();
    for workspace in std::fs::read_dir(workspaces)
        .with_context(|| format!("listing {}", workspaces.display()))?
    {
        let workspace = workspace.with_context(|| format!("listing {}", workspaces.display()))?;
        let path = workspace.path();
        // A room pruned since the listing carries no tasks to protect.
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        }
        for (name, entry) in instances::load_strict_from(&path)?.0 {
            let (instances, _, _) = roots.entry(entry.resolved_root()).or_default();
            instances.0.insert(name, entry);
        }
    }
    for (name, entry) in machine.0 {
        let (_, machine, _) = roots.entry(entry.resolved_root()).or_default();
        machine.0.insert(name, entry);
    }
    for root in crate::trust::granted_roots_with_roots(config_root)? {
        match crate::config::effective::project_tasks(&root, config_root) {
            Ok(Some(project)) => {
                roots.entry(root).or_default().2 = Some(project);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::debug!(
                    root = %root.display(),
                    error = %err,
                    "skipping unreadable project tasks while gathering worktree pins"
                );
            }
        }
    }
    let mut pins = Vec::new();
    for (root, (instances, machine, project)) in roots {
        let catalog = TaskCatalog::from_layers(instances, machine, project, Some(&root));
        for (name, task) in catalog.visible() {
            pins.extend(worktree_pins(
                name,
                task,
                arming.get(&task.key(name)),
                worktree_config,
                now,
            ));
        }
    }
    Ok(pins)
}

#[cfg(test)]
#[path = "catalog_pin_tests.rs"]
mod pin_tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskSource {
    Config,
    Instance,
    Project,
}

impl TaskSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Config => "machine",
            Self::Instance => "state",
            Self::Project => "project",
        }
    }

    pub fn path(self, entry: &TaskEntry) -> PathBuf {
        match self {
            Self::Config => MachineConfig::loop_path(),
            // A display path: an unreadable state tree still names where the
            // tasks would live.
            Self::Instance => instance_root(&entry.resolved_root())
                .map_or_else(|_| workspaces_dir(), |root| instances::path(&root)),
            Self::Project => config_edit::TaskStore::Project(&entry.root).path(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedTask {
    entry: TaskEntry,
    source: TaskSource,
    shape: TaskShape,
    held: Option<HeldItemRefusal>,
}

impl LoadedTask {
    pub(crate) fn new(name: &str, entry: TaskEntry, source: TaskSource) -> Self {
        let shape = TaskShape::compile_for(name, &entry, source);
        Self {
            entry,
            source,
            shape,
            held: None,
        }
    }

    pub(super) fn with_held(mut self, held: Option<HeldItemRefusal>) -> Self {
        self.held = held;
        self
    }

    pub fn held(&self) -> Option<&HeldItemRefusal> {
        self.held.as_ref()
    }

    pub(super) const fn is_held(&self) -> bool {
        self.held.is_some()
    }

    pub fn entry(&self) -> &TaskEntry {
        &self.entry
    }

    pub const fn kind(&self) -> super::TaskKind {
        self.shape.kind
    }

    /// The binding key of this task's record: what arming, strike and fire views index by.
    pub fn key(&self, name: &str) -> String {
        self.binding(name).key()
    }

    pub fn key_for_root(&self, name: &str, root: &Path) -> String {
        Binding::for_task(name, self.source(), root).key()
    }

    pub fn binding(&self, name: &str) -> Binding {
        Binding::for_task(name, self.source(), &self.entry().resolved_root())
    }

    pub fn enable(
        &self,
        name: &str,
        observed: Option<&Arming>,
        now: Timestamp,
    ) -> Result<Option<Arming>> {
        let binding = self.binding(name);
        let already = ArmState::resolve(observed, self.source(), now) == ArmState::Live
            && observed.is_none_or(|record| record.enabled && record.strikes.is_none());
        if already {
            strikes::clear(&binding)?;
            return Ok(None);
        }
        let enabled = arming::enable(&binding)?;
        strikes::clear(&binding)?;
        Ok(Some(enabled))
    }

    pub const fn source(&self) -> TaskSource {
        self.source
    }

    pub fn action(&self) -> Result<&TaskAction, &TaskActionErr> {
        self.shape.action()
    }

    pub fn trigger(&self) -> &std::result::Result<ParsedTrigger, ScheduleErr> {
        self.shape.trigger()
    }

    pub(super) const fn is_ephemeral(&self) -> bool {
        self.shape.is_ephemeral()
    }
}

#[derive(Clone, Debug)]
pub struct TaskCatalog {
    visible: BTreeMap<String, LoadedTask>,
    shadowed: BTreeMap<String, Vec<LoadedTask>>,
    skipped_machine: Tasks,
    /// The binding of every row the catalog read, skipped machine rows included: what gc
    /// keeps a live task record for.
    row_bindings: BTreeSet<Binding>,
    project_root: Option<PathBuf>,
    project_tasks_unavailable: bool,
}

impl TaskCatalog {
    /// Strict interactive load. Malformed machine, instance, or project state
    /// fails at command entry.
    pub fn load(project_root: Option<&Path>) -> Result<Self> {
        Self::load_scoped(project_root, false)
    }

    /// Strict room-only load, filtering machine tasks before name precedence.
    pub fn load_room(root: &Path) -> Result<Self> {
        Self::load_scoped(Some(root), true)
    }

    /// Whether a strict catalog load failed reading machine or instance tasks.
    pub fn source_unavailable(error: &anyhow::Error) -> bool {
        error.is::<crate::config::ConfigErr>()
            || matches!(
                error.downcast_ref::<instances::InstanceErr>(),
                Some(instances::InstanceErr::Read { .. } | instances::InstanceErr::Parse { .. })
            )
    }

    fn load_scoped(project_root: Option<&Path>, room_only: bool) -> Result<Self> {
        let instances = project_root
            .map(|root| anyhow::Ok(instances::load_strict_from(&instance_root(root)?)?))
            .transpose()?
            .unwrap_or_default();
        let machine = MachineConfig::load_loop().context("reading per-machine loop.toml")?;
        let mut machine_tasks = machine.tasks;
        if room_only {
            machine_tasks
                .0
                .retain(|_, entry| Some(entry.resolved_root().as_path()) == project_root);
        }
        let project = project_root
            .map(|root| crate::config::effective::project_tasks(root, &rimz_home()))
            .transpose()?
            .flatten();
        Ok(
            Self::from_layers(instances, machine_tasks, project, project_root)
                .with_skipped_machine(machine.skipped_tasks),
        )
    }

    /// Best-effort load for elder, doctor, and maintenance reads.
    pub fn load_lenient(project_root: Option<&Path>) -> Self {
        let state_root = project_root.and_then(|root| instance_root(root).ok());
        Self::lenient(project_root, state_root.as_deref())
    }

    /// Best-effort load of the room at `project_root`, its instance rows read from the
    /// room's own `state` rather than resolved from the root.
    pub fn load_room_lenient(project_root: &Path, state: &StatePaths) -> Self {
        Self::lenient(Some(project_root), Some(&state.root))
    }

    fn lenient(project_root: Option<&Path>, state_root: Option<&Path>) -> Self {
        let instances = state_root.map(instances::load_from).unwrap_or_default();
        let machine = LoopConfig::load_lenient();
        let project = project_root.and_then(|root| {
            crate::config::effective::project_tasks(root, &rimz_home())
                .ok()
                .flatten()
        });
        Self::from_layers(instances, machine.tasks, project, project_root)
            .with_skipped_machine(machine.skipped_tasks)
    }

    fn from_layers(
        instances: Tasks,
        machine: Tasks,
        project: Option<ProjectTasks>,
        project_root: Option<&Path>,
    ) -> Self {
        let mut row_bindings = instances
            .0
            .iter()
            .map(|(name, entry)| {
                Binding::for_task(name, TaskSource::Instance, &entry.resolved_root())
            })
            .chain(machine.0.iter().map(|(name, entry)| {
                Binding::for_task(name, TaskSource::Config, &entry.resolved_root())
            }))
            .collect::<BTreeSet<_>>();
        if let Some(project) = &project {
            row_bindings.extend(project.tasks.0.iter().map(|(name, entry)| {
                Binding::for_task(name, TaskSource::Project, &entry.resolved_root())
            }));
        }
        let project_tasks_unavailable = project
            .as_ref()
            .is_some_and(|project| project.source_unavailable);
        let (mut visible, mut shadowed) = merge_base(instances, machine);
        if let Some(mut project) = project {
            for (name, entry) in project.tasks.0 {
                let held = project.held.remove(&name);
                let task = LoadedTask::new(&name, entry, TaskSource::Project).with_held(held);
                if let Some(previous) = visible.insert(name.clone(), task) {
                    shadowed.entry(name).or_default().push(previous);
                }
            }
        }
        Self {
            visible,
            shadowed,
            skipped_machine: Tasks::default(),
            row_bindings,
            project_root: project_root.map(Path::to_path_buf),
            project_tasks_unavailable,
        }
    }

    fn with_skipped_machine(mut self, tasks: Tasks) -> Self {
        self.row_bindings.extend(
            tasks
                .0
                .iter()
                .map(|(name, entry)| Binding::for_task(name, TaskSource::Config, &entry.root)),
        );
        self.skipped_machine = tasks;
        self
    }

    pub fn visible(&self) -> &BTreeMap<String, LoadedTask> {
        &self.visible
    }

    pub fn named_rows<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a LoadedTask> {
        self.visible.get(name).into_iter().chain(
            self.shadowed
                .get(name)
                .into_iter()
                .flat_map(|rows| rows.iter()),
        )
    }

    pub(super) fn for_binding(&self, binding: &Binding) -> Option<&LoadedTask> {
        let mut fallback = None;
        for task in self.named_rows(&binding.name) {
            if task.binding(&binding.name) != *binding {
                continue;
            }
            if !task.is_held() {
                return Some(task);
            }
            fallback.get_or_insert(task);
        }
        fallback
    }

    pub(super) fn watcher_for(&self, name: &str) -> Option<&LoadedTask> {
        self.named_rows(name)
            .find(|task| !task.is_held() && task.entry().watch.is_some())
            .or_else(|| self.visible.get(name))
    }

    pub(super) fn shadowed_watch_tasks(&self) -> impl Iterator<Item = (&str, &LoadedTask)> {
        self.shadowed.iter().flat_map(|(name, rows)| {
            rows.iter()
                .filter(|task| {
                    task.source() == TaskSource::Instance
                        && !task.is_held()
                        && task.entry().watch.is_some()
                })
                .map(move |task| (name.as_str(), task))
        })
    }

    /// A `loop-<petname>` name no task of the catalog holds, for a `rimz loop add` without one.
    pub(super) fn mint_name(&self) -> String {
        let taken = |name: &str| {
            self.visible.contains_key(name) || self.skipped_machine.0.contains_key(name)
        };
        let petname = crate::agents::petname::mint(|name| taken(&format!("loop-{name}")));
        format!("loop-{petname}")
    }

    /// Hold the lock every task-store edit takes, so a check of the rows read under it still
    /// holds when an edit made under it writes.
    pub(crate) fn lock_edits() -> crate::disk::lock::Result<config_edit::EditLock> {
        config_edit::EditLock::acquire()
    }

    /// Whether a machine row of this name exists that loading skipped, so its booker is unknown.
    pub(super) fn skipped_machine_row(&self, name: &str) -> bool {
        self.skipped_machine.0.contains_key(name)
    }

    pub(crate) fn replace_machine(&self, name: &str, entry: &TaskEntry) -> Result<TaskMutation> {
        let _held = config_edit::EditLock::acquire()?;
        if self.visible.get(name).map(LoadedTask::source) == Some(TaskSource::Project) {
            bail!(
                "loop task `{name}` is project-owned in {}; use `rimz loop add --project` or choose another name",
                config_edit::TaskStore::Project(&entry.root)
                    .path()
                    .display()
            );
        }
        let instance_root = StatePaths::for_project_root(&entry.resolved_root())?;
        if entry.wait.is_some() || super::ephemeral_lifetime(entry) {
            crate::workspace::record::read(&instance_root.workspace_record).map_err(|_| {
                crate::workspace::WorkspaceErr::NoRoom {
                    location: format!("at {}", entry.resolved_root().display()),
                }
            })?;
            instances::insert(&instance_root, name, entry)?;
            config_edit::remove_machine_at_root(name, &entry.resolved_root())?;
        } else {
            config_edit::set_entry(config_edit::TaskStore::Machine, name, entry)?;
            instances::remove(&instance_root, name, None)?;
        }
        let source = TaskSource::from_entry(entry);
        self.clear_task_state(name, &entry.resolved_root())?;
        let binding = Binding::for_task(name, source, &entry.resolved_root());
        Ok(TaskMutation {
            changed: true,
            cleared_overlays: mint(&binding, None)?,
            project_trust: None,
        })
    }

    pub(super) fn replace_project(
        &self,
        name: &str,
        project_root: &Path,
        entry: &TaskEntry,
    ) -> Result<TaskMutation> {
        let _held = config_edit::EditLock::acquire()?;
        let item = ItemId::new(ItemKind::Task, name);
        let existed = config_edit::has_project_row(project_root, name)?;
        let auto_grant = !existed || crate::trust::is_item_granted(project_root, &item)?;
        config_edit::set_entry(config_edit::TaskStore::Project(project_root), name, entry)?;
        let project_trust = if auto_grant {
            crate::trust::grant_item(project_root, &item)?;
            ProjectTrustMutation::Granted
        } else {
            ProjectTrustMutation::Held {
                project_root: project_root.to_path_buf(),
                item,
            }
        };
        self.clear_task_state(name, project_root)?;
        let enabled = Arming {
            enabled: true,
            at: Some(Timestamp::now()),
            pause_until: None,
            strikes: None,
        };
        Ok(TaskMutation {
            changed: true,
            cleared_overlays: mint(
                &Binding::for_task(name, TaskSource::Project, project_root),
                Some(enabled),
            )?,
            project_trust: Some(project_trust),
        })
    }

    pub fn remove(&self, name: &str) -> Result<TaskMutation> {
        self.remove_with(name, |paths, root, id| {
            cancel_unacted_runs(paths, root, id, "loop task removed")
        })
    }

    /// Removes the task as [`Self::remove`] does while its booking is still `booked_by`, the one
    /// the caller was checked against, and else leaves it and changes nothing. It cancels none
    /// of the task's runs, unacted ones included, and starts no process: each live run is
    /// released from the task and keeps going. Returns what the task fired that is still alive
    /// (`agents` are the room's audit rows, read for the agents it launched), each by its fire
    /// and the launch's own id, read before the removal so a failed read leaves the task booked.
    pub fn remove_keeping_runs<'a>(
        &self,
        name: &str,
        booked_by: &[crate::agents::LaunchedBy],
        agents: impl IntoIterator<Item = &'a crate::agents::AgentState> + Clone,
    ) -> Result<(TaskMutation, Vec<super::launches::AliveLaunch>)> {
        let Some(task) = self
            .visible
            .get(name)
            .filter(|task| task.entry().booked_by == booked_by)
        else {
            return Ok((TaskMutation::default(), Vec::new()));
        };
        let records = super::task_record::load()?;
        let alive = match records.live(&task.binding(name).key()) {
            Some((id, _)) => {
                let paths = StatePaths::for_project_root(&task.entry().resolved_root())?;
                super::launches::alive(id, &paths, agents)?
            }
            None => Vec::new(),
        };
        let mutation = self.remove_with(name, |_, _, _| Ok(()))?;
        Ok((mutation, alive))
    }

    /// The removal both entries share; `settle_runs` acts on the task's runs once its
    /// definition is gone and before its backlog and runs are released.
    fn remove_with(
        &self,
        name: &str,
        settle_runs: impl FnOnce(&StatePaths, &Path, &TaskId) -> Result<()>,
    ) -> Result<TaskMutation> {
        let _held = config_edit::EditLock::acquire()?;
        let Some(task) = self.visible.get(name) else {
            let Some(entry) = self.skipped_machine.0.get(name) else {
                return Ok(TaskMutation::default());
            };
            return Ok(TaskMutation {
                changed: config_edit::remove(config_edit::TaskStore::Machine, name)?,
                cleared_overlays: retire(
                    &Binding::for_task(name, TaskSource::Config, &entry.root),
                    false,
                )?,
                project_trust: None,
            });
        };
        let root = task.entry().resolved_root();
        let binding = task.binding(name);
        let id = super::task_record::load()?
            .live(&binding.key())
            .map(|(id, _)| id.clone());
        let project_item = (task.source() == TaskSource::Project).then(|| {
            let item = ItemId::new(ItemKind::Task, name);
            let was_granted = crate::trust::is_item_granted(&task.entry().root, &item);
            was_granted.map(|granted| (task.entry().root.clone(), item, granted))
        });
        let project_item = project_item.transpose()?;
        let changed = remove_definition(name, task)?;
        let project_trust = if changed {
            match project_item {
                Some((project_root, item, true)) => {
                    crate::trust::remove_item_grant_record(&project_root, &item)?;
                    Some(ProjectTrustMutation::Kept)
                }
                Some((project_root, item, false)) => {
                    crate::trust::remove_item_grant_record(&project_root, &item)?;
                    None
                }
                None => None,
            }
        } else {
            None
        };
        if changed && let Some(id) = &id {
            let paths = StatePaths::for_project_root(&root)?;
            settle_runs(&paths, &root, id)?;
            super::backlog_store::remove(&paths, id.as_str())?;
            release_task_runs(&paths, id)?;
        }
        Ok(TaskMutation {
            changed,
            cleared_overlays: retire(&binding, false)?,
            project_trust,
        })
    }

    /// Rename a task's row and rebind its record; nothing else moves, since every other record
    /// of the task is keyed by its id.
    pub fn rename(&self, name: &str, new_name: &str) -> Result<TaskMutation> {
        let _held = config_edit::EditLock::acquire()?;
        if self.visible.contains_key(new_name) || self.skipped_machine.0.contains_key(new_name) {
            bail!("loop task `{new_name}` already exists");
        }
        let Some(task) = self.visible.get(name) else {
            let Some(entry) = self.skipped_machine.0.get(name) else {
                return Ok(TaskMutation::default());
            };
            let changed = config_edit::rename(config_edit::TaskStore::Machine, name, new_name)?;
            let rebound = rebind(
                &Binding::for_task(name, TaskSource::Config, &entry.root),
                Binding::for_task(new_name, TaskSource::Config, &entry.root),
            )?;
            return Ok(TaskMutation {
                changed,
                cleared_overlays: rebound,
                project_trust: None,
            });
        };
        let project_pre = (task.source() == TaskSource::Project)
            .then(|| {
                let old_item = ItemId::new(ItemKind::Task, name);
                crate::trust::is_item_granted(&task.entry().root, &old_item)
                    .map(|granted| (task.entry().root.clone(), old_item, granted))
            })
            .transpose()?;
        let changed = match task.source() {
            TaskSource::Config => {
                config_edit::rename(config_edit::TaskStore::Machine, name, new_name)?
            }
            TaskSource::Instance => instances::rename(
                &StatePaths::for_project_root(&task.entry().resolved_root())?,
                name,
                new_name,
            )?,
            TaskSource::Project => config_edit::rename(
                config_edit::TaskStore::Project(&task.entry().root),
                name,
                new_name,
            )?,
        };
        let project_trust = if changed {
            match project_pre {
                Some((project_root, old_item, true)) => {
                    let new_item = ItemId::new(ItemKind::Task, new_name);
                    crate::trust::grant_item(&project_root, &new_item)?;
                    crate::trust::remove_item_grant_record(&project_root, &old_item)?;
                    Some(ProjectTrustMutation::Kept)
                }
                Some((project_root, old_item, false)) => {
                    crate::trust::remove_item_grant_record(&project_root, &old_item)?;
                    let new_item = ItemId::new(ItemKind::Task, new_name);
                    if crate::trust::is_item_granted(&project_root, &new_item)? {
                        Some(ProjectTrustMutation::Granted)
                    } else {
                        Some(ProjectTrustMutation::Held {
                            project_root,
                            item: new_item,
                        })
                    }
                }
                None => None,
            }
        } else {
            None
        };
        Ok(TaskMutation {
            changed,
            cleared_overlays: rebind(&task.binding(name), task.binding(new_name))?,
            project_trust,
        })
    }

    pub(super) fn consume_task(&self, name: &str, task: &LoadedTask) -> Result<TaskMutation> {
        let changed = remove_definition(name, task)?;
        retire(&task.binding(name), false)?;
        Ok(TaskMutation {
            changed,
            cleared_overlays: false,
            project_trust: None,
        })
    }

    /// Consume instance row `name` when a live join claims its outcome, retiring its task
    /// record as a consumed fire does; `false` when no claim holds.
    pub(super) fn consume_joined(&self, name: &str, now: jiff::Timestamp) -> Result<bool> {
        let Some(task) = self
            .named_rows(name)
            .find(|task| task.source() == TaskSource::Instance)
        else {
            return Ok(false);
        };
        let paths = StatePaths::for_project_root(&task.entry().resolved_root())?;
        if !instances::take_joined(&paths, name, task.entry(), now)? {
            return Ok(false);
        }
        if task.entry().watch.is_some() {
            let output = super::signal::wait_output_path(&paths, name, task.entry());
            if let Err(err) = super::signal::clear_wait_verdict(&output) {
                tracing::warn!(task = name, error = %err, "clearing wait verdict sidecar");
            }
        }
        retire(&task.binding(name), false)?;
        Ok(true)
    }

    /// Before a task is replaced: cancel its live runs that have not acted and drop its
    /// waiting triggers, at its new root and at the root it had.
    fn clear_task_state(&self, name: &str, root: &Path) -> Result<()> {
        let Some(task) = self.visible.get(name) else {
            return Ok(());
        };
        let records = super::task_record::load()?;
        let Some((id, _)) = records.live(&task.key(name)) else {
            return Ok(());
        };
        let old_root = task.entry().resolved_root();
        let roots = if old_root == root {
            vec![old_root]
        } else {
            vec![root.to_owned(), old_root]
        };
        for root in roots {
            let paths = StatePaths::for_project_root(&root)?;
            cancel_unacted_runs(&paths, &root, id, "loop task redefined")?;
            super::backlog_store::remove(&paths, id.as_str())?;
        }
        Ok(())
    }

    /// Prune the task record: retire a live record of the catalog's scopes whose row is gone,
    /// drop a settled mark or per-checkout condition latch whose checkout is gone, and delete a
    /// retired record once every fire it marked is recorded, each only once nothing shows it
    /// (`Shown`). Also removes the files the task record replaced.
    pub fn prune_records(&self) -> Result<usize> {
        let scopes = Scope::known(
            (!self.project_tasks_unavailable)
                .then_some(self.project_root.as_deref())
                .flatten(),
        );
        let records = super::task_record::load()?;
        let shown = Shown::read(&records);
        let now = Timestamp::now();
        let pruned = task_record_store::mutate(|records| {
            let before = records.clone();
            for (id, record) in &mut records.tasks {
                if record.is_live()
                    && scopes.contains(&record.binding.scope)
                    && !self.row_bindings.contains(&record.binding)
                {
                    record.retired_at = Some(now);
                }
                let launched = shown.launched.contains(id);
                record.marks.retain(|checkout, mark| {
                    mark.result.is_none() || checkout.is_dir() || launched
                });
                record.condition_latches.retain(|checkout, _| {
                    checkout.is_empty() || !super::task_record::checkout_gone(Path::new(checkout))
                });
            }
            records.tasks.retain(|id, record| {
                record.is_live()
                    || record.marks.values().any(|mark| mark.result.is_none())
                    || shown.launched.contains(id)
                    || shown.logged.contains(id)
            });
            before
                .tasks
                .iter()
                .filter(|(id, record)| records.tasks.get(id) != Some(record))
                .count()
        })?;
        let room = self
            .project_root
            .as_deref()
            .map(StatePaths::for_project_root)
            .transpose()?;
        Ok(pruned + sweep_retired_files(room.as_ref()))
    }

    pub fn reap_dead_deliveries() -> Result<usize> {
        let catalog = Self::load_lenient(None);
        let mut reaped = catalog.reap_catalog_deliveries()?;
        for root in workspace_instance_roots() {
            reaped += Self::reap_dead_deliveries_for(&root)?;
        }
        Ok(reaped)
    }

    /// Reap this room's instance rows without loading machine or project tasks.
    pub fn reap_dead_deliveries_for(project_root: &Path) -> Result<usize> {
        Self::from_layers(
            instances::load_from(&instance_root(project_root)?),
            Tasks::default(),
            None,
            Some(project_root),
        )
        .reap_catalog_deliveries()
    }

    fn reap_catalog_deliveries(&self) -> Result<usize> {
        let mut reaped = 0;
        let rows: Vec<(String, LoadedTask)> =
            self.visible
                .iter()
                .map(|(name, task)| (name.clone(), task.clone()))
                .chain(self.shadowed.iter().flat_map(|(name, tasks)| {
                    tasks.iter().map(|task| (name.clone(), task.clone()))
                }))
                .collect();
        for (name, task) in rows {
            if task.source() == TaskSource::Project {
                continue;
            }
            let target = match task.action() {
                Ok(TaskAction::Deliver(target)) => target.clone(),
                Ok(TaskAction::Shell(_) | TaskAction::Launch(_))
                | Err(TaskActionErr::Refused { .. } | TaskActionErr::ProjectRefused { .. }) => {
                    continue;
                }
                // RimZ is the only writer of instance rows, so one that no
                // longer compiles can never fire or retire: reap it. User-owned
                // rows keep rendering `<invalid>` for the user to fix.
                Err(err) if task.source() == TaskSource::Instance => {
                    tracing::debug!(task = %name, error = %err, "undeliverable loop instance reaped by schedule gc");
                    self.reap_scheduled(&name, &task)?;
                    reaped += 1;
                    continue;
                }
                Err(err) => {
                    tracing::debug!(task = %name, error = %err, "invalid loop task skipped by schedule gc");
                    continue;
                }
            };
            match delivery_holder(&task.entry().resolved_root(), &target) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    self.reap_scheduled(&name, &task)?;
                    reaped += 1;
                }
                Err(err) => {
                    tracing::debug!(task = %name, error = %err, "loop schedule gc skipped task");
                }
            }
        }
        Ok(reaped)
    }

    fn reap_scheduled(&self, name: &str, task: &LoadedTask) -> Result<()> {
        if task
            .trigger()
            .as_ref()
            .is_ok_and(|parsed| match parsed.trigger {
                super::Trigger::Watch(_) => true,
                super::Trigger::Schedule(_)
                | super::Trigger::Signal { .. }
                | super::Trigger::Condition { .. } => false,
            })
            && let Some(runtime) =
                WorkspaceResolver::persisted_project_root(task.entry().resolved_root())
                    .ok()
                    .and_then(|root| RuntimePaths::for_project_root(&root).ok())
        {
            let _ = super::signal::stop_watcher(&runtime, name);
        }
        self.consume_task(name, task)?;
        Ok(())
    }
}

/// The task's runs that have not ended, by id, and whether each has launched an agent or a team.
fn task_runs(
    paths: &StatePaths,
    task: &crate::ids::TaskId,
) -> Result<Vec<(crate::ids::WorkflowRunId, bool)>> {
    if !paths.root.exists() {
        return Ok(Vec::new());
    }
    Ok(crate::store::workflow_run::list(paths)?
        .into_iter()
        .filter(|run| {
            run.ended.is_none() && run.starter.fire().is_some_and(|fire| fire.task() == *task)
        })
        .map(|run| (run.id, run.launches > 0))
        .collect())
}

/// Release a removed task's runs that have not ended: each stops reporting to loop and names
/// no task. An ended run still owed its report keeps it, and reports under the task's id.
fn release_task_runs(paths: &StatePaths, task: &crate::ids::TaskId) -> Result<()> {
    if !paths.root.exists() {
        return Ok(());
    }
    let guard = crate::disk::lock::WorkspaceLock::acquire(&paths.workspace_lock)?;
    for (run, _) in task_runs(paths, task)? {
        crate::harness::workflow_run::release(paths, &run, &guard)?;
    }
    Ok(())
}

/// Cancel the task's runs that have not ended and have not launched an agent or a team, each
/// in a detached `rimz workflow cancel`, which reports the run `canceled`; runs that launched
/// one keep going. `reason` names why in the warning a failed spawn leaves.
fn cancel_unacted_runs(
    paths: &StatePaths,
    root: &Path,
    task: &crate::ids::TaskId,
    reason: &str,
) -> Result<()> {
    for (run, acted) in task_runs(paths, task)? {
        if acted {
            continue;
        }
        let mut args: Vec<std::ffi::OsString> = vec!["--root".into(), root.into()];
        args.extend(crate::harness::workflow_run::cancel_args(&run));
        let spawned = RuntimePaths::for_state(paths)
            .map_err(anyhow::Error::from)
            .and_then(|runtime| {
                crate::child_process::spawn_detached_rimz(&runtime, &args, "loop-redefine")
                    .map_err(anyhow::Error::from)
            });
        if let Err(error) = spawned {
            tracing::warn!(
                %task,
                %run,
                reason,
                error = %format!("{error:#}"),
                "cannot cancel a run of a changed loop task"
            );
        }
    }
    Ok(())
}

/// The files the task record replaced: the machine's arming, strike and fire overlays, and a
/// room's workflow launch memory and capacity waits, each with its lock.
const RETIRED_MACHINE_FILES: [&str; 4] = [
    "loop-arming",
    "loop-strikes",
    "loop-strike-runs",
    "loop-fires",
];
const RETIRED_ROOM_FILES: [&str; 3] = [
    "loop-workflow-launches",
    "loop-capacity-waits",
    "loop-launches",
];

/// What still shows a task's record, so `rimz gc` keeps it once its fires are settled.
struct Shown {
    /// A launch carrying one of the task's fire ids is alive, or a worktree marker carries one,
    /// in a room its marks name; or such a room does not read.
    launched: BTreeSet<TaskId>,
    /// A row of the machine's loop run history, current or rotated, names the task.
    logged: BTreeSet<TaskId>,
}

impl Shown {
    fn read(records: &super::task_record::TaskRecords) -> Self {
        let mut rooms = BTreeMap::<PathBuf, Option<ShownRoom>>::new();
        let mut launched = BTreeSet::new();
        for (id, record) in &records.tasks {
            for checkout in record.marks.keys() {
                let Ok(root) = WorkspaceResolver::persisted_project_root(checkout) else {
                    launched.insert(id.clone());
                    break;
                };
                let room = rooms
                    .entry(root)
                    .or_insert_with_key(|root| ShownRoom::read(root));
                if room.as_ref().is_none_or(|room| room.shows(id)) {
                    launched.insert(id.clone());
                    break;
                }
            }
        }
        Self {
            launched,
            logged: super::run_log::logged_task_ids(),
        }
    }
}

/// One room's state as [`Shown`] reads it.
struct ShownRoom {
    paths: StatePaths,
    agents: Vec<crate::agents::AgentState>,
    /// The tasks whose fire ids the room's worktree markers carry.
    marked: BTreeSet<TaskId>,
}

impl ShownRoom {
    /// The room at `root`; `None` when its state or its worktrees do not read.
    fn read(root: &Path) -> Option<Self> {
        let read = || -> Result<Self> {
            let paths = StatePaths::for_project_root(root)?;
            let agents = super::launches::room_agents(&paths)?;
            let owned = if root.is_dir() {
                match crate::worktree::discover_owned(root) {
                    Err(crate::worktree::WorktreeErr::NotRepo) => Vec::new(),
                    owned => owned?,
                }
            } else {
                Vec::new()
            };
            let marked = owned
                .into_iter()
                .filter_map(|tree| tree.marker.loop_fire.map(|fire| fire.task()))
                .collect();
            Ok(Self {
                paths,
                agents,
                marked,
            })
        };
        read()
            .inspect_err(|error| {
                tracing::debug!(
                    root = %root.display(),
                    error = %format!("{error:#}"),
                    "room unreadable; its loop task records kept"
                );
            })
            .ok()
    }

    /// Whether the room shows task `id`: a worktree marker carries one of its fire ids, or a
    /// launch carrying one is alive. A read that fails shows it.
    fn shows(&self, id: &TaskId) -> bool {
        self.marked.contains(id)
            || super::launches::alive(id, &self.paths, &self.agents)
                .map_or(true, |alive| !alive.is_empty())
    }
}

fn sweep_retired_files(room: Option<&StatePaths>) -> usize {
    let loops = crate::disk::paths::loops_dir();
    let machine = RETIRED_MACHINE_FILES.iter().flat_map(|stem| {
        [
            loops.join(format!("{stem}.json")),
            loops.join(format!("{stem}.lock")),
        ]
    });
    let rooms = room.into_iter().flat_map(|paths| {
        RETIRED_ROOM_FILES.iter().flat_map(move |stem| {
            [
                StatePaths::class_path(
                    &paths.root,
                    crate::disk::paths::Class::Records,
                    format!("{stem}.json"),
                ),
                paths.lock_path(&format!("{stem}.lock")),
            ]
        })
    });
    machine
        .chain(rooms)
        .filter(|path| std::fs::remove_file(path).is_ok())
        .count()
}

impl TaskSource {
    fn from_entry(entry: &TaskEntry) -> Self {
        if entry.wait.is_some() || super::ephemeral_lifetime(entry) {
            Self::Instance
        } else {
            Self::Config
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectTrustMutation {
    Granted,
    Kept,
    Held { project_root: PathBuf, item: ItemId },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskMutation {
    pub changed: bool,
    pub cleared_overlays: bool,
    pub project_trust: Option<ProjectTrustMutation>,
}

fn merge_base(
    instances: Tasks,
    machine: Tasks,
) -> (
    BTreeMap<String, LoadedTask>,
    BTreeMap<String, Vec<LoadedTask>>,
) {
    let mut tasks = instances
        .0
        .into_iter()
        .map(|(name, entry)| {
            let task = LoadedTask::new(&name, entry, TaskSource::Instance);
            (name, task)
        })
        .collect::<BTreeMap<_, _>>();
    let mut shadowed = BTreeMap::<String, Vec<LoadedTask>>::new();
    for (name, entry) in machine.0 {
        if tasks
            .get(&name)
            .is_some_and(|task| task.entry().resolved_root() != entry.resolved_root())
        {
            continue;
        }
        let task = LoadedTask::new(&name, entry, TaskSource::Config);
        if let Some(previous) = tasks.insert(name.clone(), task) {
            shadowed.entry(name).or_default().push(previous);
        }
    }
    (tasks, shadowed)
}

/// Mint a record for a task added over `binding`, retiring the one it replaces; whether that
/// one held arming or strikes.
fn mint(
    binding: &Binding,
    arming: Option<Arming>,
) -> std::result::Result<bool, task_record_store::TaskStoreErr> {
    task_record_store::mutate(|records| {
        let cleared = records
            .live(&binding.key())
            .is_some_and(|(_, record)| record.arming.is_some() || record.strikes > 0);
        let id = records.mint(binding, Timestamp::now());
        if let Some(record) = records.get_mut(&id) {
            record.arming = arming;
        }
        cleared
    })
}

/// Retire the record bound to `binding`, or delete it (a live record no row holds, under a
/// name a new delivery takes); whether it held arming or strikes.
pub(super) fn retire(
    binding: &Binding,
    delete: bool,
) -> std::result::Result<bool, task_record_store::TaskStoreErr> {
    let key = binding.key();
    let holds = |records: &super::task_record::TaskRecords| {
        records
            .live(&key)
            .is_some_and(|(_, record)| record.arming.is_some() || record.strikes > 0)
    };
    if super::task_record::load()?.live(&key).is_none() {
        return Ok(false);
    }
    task_record_store::mutate(|records| {
        let held = holds(records);
        if delete {
            records.delete(&key);
        } else {
            records.retire(&key, Timestamp::now());
        }
        held
    })
}

/// Move the record bound to `old` onto `new`; whether there was one.
fn rebind(
    old: &Binding,
    new: Binding,
) -> std::result::Result<bool, task_record_store::TaskStoreErr> {
    let key = old.key();
    if super::task_record::load()?.live(&key).is_none() {
        return Ok(false);
    }
    task_record_store::mutate(|records| records.rebind(&key, new, Timestamp::now()))
}

fn remove_definition(name: &str, task: &LoadedTask) -> Result<bool> {
    match task.source() {
        TaskSource::Config => Ok(config_edit::remove(config_edit::TaskStore::Machine, name)?),
        TaskSource::Instance => {
            let paths = StatePaths::for_project_root(&task.entry().resolved_root())?;
            let removed = instances::remove(&paths, name, Some(task.entry()))?;
            if removed && task.entry().watch.is_some() {
                let output = super::signal::wait_output_path(&paths, name, task.entry());
                if let Err(err) = super::signal::clear_wait_verdict(&output) {
                    tracing::warn!(task = name, error = %err, "clearing wait verdict sidecar");
                }
            }
            Ok(removed)
        }
        TaskSource::Project => Ok(config_edit::remove(
            config_edit::TaskStore::Project(&task.entry().root),
            name,
        )?),
    }
}

/// Where a wake for `target`, armed in the room at `root`, goes now: the
/// session its agent's holder runs as, read on Audit rows so a session a
/// restart or molt replaced still resolves, or `None` once the agent has ended
/// or its room is gone. A provisional session is a holder still starting,
/// which a wake can only queue for under the handle the holder's row carries.
pub(super) fn delivery_holder(
    root: &Path,
    target: &crate::config::TaskTarget,
) -> Result<Option<crate::config::TaskTarget>> {
    let project_root = WorkspaceResolver::persisted_project_root(root)
        .with_context(|| format!("resolving persisted project root at {}", root.display()))?;
    let paths = StatePaths::for_project_root(&project_root)?;
    if crate::workspace::record::read(&paths.workspace_record).is_err() {
        return Ok(None);
    }
    let runtime = RuntimePaths::for_state(&paths)?;
    let Some(store) = Store::open_existing(paths, runtime) else {
        return Ok(None);
    };
    let rows = store.audit_rows().context("reading agent rows")?;
    Ok(super::pending::target_holder(rows.iter(), target)
        .filter(|holder| !holder.session_over())
        .map(|holder| crate::config::TaskTarget {
            kind: holder.kind.clone(),
            session: holder.agent_id.clone(),
            handle: holder
                .name
                .as_ref()
                .filter(|_| holder.agent_id.is_provisional())
                .map_or_else(
                    || target.handle.clone(),
                    |name| match crate::address::lane_label(holder) {
                        Some(lane) => format!("@{name}#{lane}"),
                        None => format!("@{name}"),
                    },
                ),
        }))
}

#[cfg(test)]
mod tests;
