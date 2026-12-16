//! Room-scoped loop list model and presentation.

use super::*;
use crate::cli::wake_view;
use rimz::config::WatchSpec;
use rimz::harness::schedule::attention::{self, Attention, InProgress};
use rimz::harness::schedule::task_record::{self, FireMark};
use rimz::harness::schedule::{TaskKind, Trigger};
use rimz::ids::TaskId;
use serde::Serialize;

#[path = "list_render.rs"]
mod text;
#[path = "list_watch.rs"]
mod watch;
pub(super) use crate::cli::wake_view::worktree_name;
#[cfg(test)]
use watch::wrap_trigger;

#[cfg(test)]
#[path = "list_tests.rs"]
mod tests;

pub(super) fn run(args: ListArgs, globals: &GlobalFlags) -> Result<()> {
    let workspace = WorkspaceResolver::resolve_participant(".", globals.root.clone()).ok();
    let mut held_stats = run_log::HeldStats::new(&rimz::disk::paths::logs_dir());
    let mut model = load(workspace.as_ref(), LoadScope::AllRooms, &mut held_stats)?;
    if globals.root.is_none()
        && workspace.as_ref().is_some_and(|workspace| {
            workspace.root_class == rimz::workspace::RootClass::Directory
                && StatePaths::for_project_root(&workspace.project_root)
                    .is_ok_and(|paths| !paths.workspace_record.exists())
        })
        && model
            .rooms
            .iter()
            .any(|room| room.here && room.tasks.is_empty() && room.retired.is_empty())
    {
        model.rooms.retain(|room| !room.here);
        model.caller_root = None;
    }
    let caller = workspace
        .as_ref()
        .and_then(|workspace| super::super::open_existing_store(workspace).ok().flatten())
        .and_then(|store| {
            let caller = super::super::send::resolve_caller(&store).ok().flatten()?;
            let projection = store.runtime_projection(rimz::RuntimeScope::Audit).ok()?;
            let agent = rimz::harness::ancestry::resolve_launch_caller(&projection.agents, &caller)
                .ok()
                .filter(|agent| agent.ended_at.is_none())
                .cloned()?;
            Some((agent, projection.agents))
        });
    let rows = caller
        .as_ref()
        .map(|(_, agents)| agents.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    for row in model.rooms.iter_mut().flat_map(|room| &mut room.tasks) {
        row.you = row
            .task
            .as_ref()
            .and_then(|task| task.entry().wait.as_ref())
            .zip(caller.as_ref())
            .is_some_and(|(target, (agent, _))| {
                rimz::harness::schedule::pending::wait_of(&rows, target, agent)
            });
        if row.you && row.attention == Some(Attention::Lost) {
            row.reason.push_str(" (you)");
        }
    }
    for warning in &model.warnings {
        writeln!(
            ui::err(),
            "{} {warning}",
            ui::paint(ui::palette::warn().bold(), "warning:")
        )?;
    }
    let all = args.all || model.caller_root.is_none();
    let rooms = model
        .rooms
        .iter()
        .filter(|room| all || room.here)
        .collect::<Vec<_>>();
    for room in &rooms {
        for notice in rimz::config::project_key_notices(&room.root) {
            if notice.task_name().is_none() {
                continue;
            }
            if room.here {
                writeln!(
                    ui::err(),
                    "{} {notice}",
                    ui::paint(ui::palette::warn().bold(), "warning:")
                )?;
            } else {
                writeln!(
                    ui::err(),
                    "{} {}: {notice}",
                    ui::paint(ui::palette::warn().bold(), "warning:"),
                    ui::home_relative(&room.root.to_string_lossy())
                )?;
            }
        }
    }
    if args.json {
        return ui::json(&serde_json::json!({"rooms": rooms}));
    }
    let width = list_width_for_stdout();
    text::write(
        &mut ui::out(),
        &model,
        &rooms,
        args.all,
        width,
        workspace
            .as_ref()
            .map(|workspace| workspace.worktree_root.as_path()),
        globals.mux,
    )
}

pub(super) fn render_watch_frame(
    out: &mut impl Write,
    workspace: &rimz::ResolvedWorkspace,
    held_stats: &mut run_log::HeldStats,
) -> Result<()> {
    let model = load(Some(workspace), LoadScope::CallerRoom, held_stats)?;
    let (cols, rows) = rimz::mux::detect_terminal_size().unwrap_or((80, 24));
    // CallerRoom with a resolved workspace always loads exactly one room.
    watch::write(
        out,
        &model.rooms[0],
        model.now,
        usize::from(cols),
        usize::from(rows),
    )?;
    Ok(())
}

struct ListModel {
    rooms: Vec<Room>,
    caller_root: Option<PathBuf>,
    now: Timestamp,
    warnings: Vec<String>,
    /// Whether the loop timer is active, read only when a loaded room is closed.
    timer_active: bool,
    theme: rimz::config::ThemeConfig,
}

#[derive(Serialize)]
struct Room {
    root: PathBuf,
    open: bool,
    here: bool,
    spend_today_usd: f64,
    tasks: Vec<TaskRow>,
    retired: Vec<Retired>,
}

#[derive(Serialize)]
struct Retired {
    name: String,
    at: Timestamp,
    result: LoopRunResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkout: Option<PathBuf>,
}

enum DoneEntry<'a> {
    Task(&'a TaskRow),
    Retired(&'a Retired),
}

impl DoneEntry<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Task(row) => &row.name,
            Self::Retired(row) => &row.name,
        }
    }

    fn at(&self) -> Timestamp {
        match self {
            Self::Task(row) => row
                .running_since
                .or_else(|| row.launch.as_ref().map(|launch| launch.at))
                .or_else(|| row.last.as_ref().map(|last| last.at))
                .unwrap_or(Timestamp::UNIX_EPOCH),
            Self::Retired(row) => row.at,
        }
    }

    fn started_at(&self) -> Option<Timestamp> {
        match self {
            Self::Task(row) => row.last_started_at(),
            Self::Retired(row) => Some(row.at),
        }
    }

    fn running(&self) -> bool {
        matches!(self, Self::Task(row) if row.state == TaskState::Running)
    }
}

fn done_entries(room: &Room) -> Vec<DoneEntry<'_>> {
    let mut entries = room
        .tasks
        .iter()
        .filter(|row| row.section == Section::Done)
        .map(DoneEntry::Task)
        .chain(room.retired.iter().map(DoneEntry::Retired))
        .collect::<Vec<_>>();
    entries.sort_by(|a, b| {
        b.running()
            .cmp(&a.running())
            .then(b.at().cmp(&a.at()))
            .then(a.name().cmp(b.name()))
    });
    entries
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Section {
    NeedsYou,
    Routine,
    Waiting,
    Done,
    WakeUps,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum TaskState {
    Live,
    Off,
    NotEnabled,
    Paused,
    Running,
    WaitsForRoom,
}

impl TaskState {
    fn label(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Off => "off",
            Self::NotEnabled => "off · repo task, enable here to run",
            Self::Paused => "paused",
            Self::Running => "running",
            Self::WaitsForRoom => "waits for room",
        }
    }

    fn observe(timing: &schedule::TaskTiming, running: bool, clocks_kept: bool) -> Self {
        if running {
            return Self::Running;
        }
        match timing.arm_state() {
            ArmState::Disabled(DisabledReason::NotEnabledHere) => Self::NotEnabled,
            ArmState::Disabled(_) => Self::Off,
            ArmState::Paused(_) => Self::Paused,
            ArmState::Live
                if !clocks_kept
                    && timing
                        .parsed()
                        .is_ok_and(|parsed| matches!(parsed.trigger, Trigger::Schedule(_))) =>
            {
                Self::WaitsForRoom
            }
            ArmState::Live => Self::Live,
        }
    }

    fn held_text(state: &schedule::TaskTimingState, now: Timestamp) -> Option<String> {
        Some(match state {
            schedule::TaskTimingState::Disabled(DisabledReason::NotEnabledHere) => {
                Self::NotEnabled.label().into()
            }
            schedule::TaskTimingState::Disabled(_) => Self::Off.label().into(),
            schedule::TaskTimingState::Paused(until) => {
                format!(
                    "{}, resumes {}",
                    Self::Paused.label(),
                    ui::rel_until(*until, now)
                )
            }
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ActionKind {
    Shell,
    Workflow,
    Agent,
    Team,
    Wake,
}

impl From<&TaskAction> for ActionKind {
    fn from(action: &TaskAction) -> Self {
        match action.kind() {
            TaskActionKind::Shell => Self::Shell,
            TaskActionKind::Workflow => Self::Workflow,
            TaskActionKind::Agent => Self::Agent,
            TaskActionKind::Team => Self::Team,
            TaskActionKind::Deliver => Self::Wake,
        }
    }
}

impl From<ActionKind> for TaskActionKind {
    fn from(kind: ActionKind) -> Self {
        match kind {
            ActionKind::Shell => Self::Shell,
            ActionKind::Workflow => Self::Workflow,
            ActionKind::Agent => Self::Agent,
            ActionKind::Team => Self::Team,
            ActionKind::Wake => Self::Deliver,
        }
    }
}

#[derive(PartialEq, Eq, Serialize)]
struct Action {
    kind: ActionKind,
    subject: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum OwnerKind {
    Team,
    Loop,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
struct Owner {
    kind: OwnerKind,
    name: String,
}

#[derive(Serialize)]
struct LastRun {
    at: Timestamp,
    result: LoopRunResult,
    ok: bool,
    streak: usize,
    #[serde(skip)]
    record: LoopRunRecord,
}

impl From<&run_log::ActingRun> for LastRun {
    fn from(acting: &run_log::ActingRun) -> Self {
        Self {
            at: acting.record.at,
            result: acting.record.result,
            ok: acting.polarity == run_log::RunPolarity::Good,
            streak: acting.streak,
            record: acting.record.clone(),
        }
    }
}

#[derive(Serialize)]
struct Heard {
    signal: String,
    at: Timestamp,
}

impl From<&run_log::HeardSignal> for Heard {
    fn from(heard: &run_log::HeardSignal) -> Self {
        Self {
            signal: heard.signal.to_string(),
            at: heard.at,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct HeldTaskView {
    pub(super) item: String,
    pub(super) kind: rimz::trust::ItemKind,
    pub(super) name: String,
    pub(super) state: rimz::trust::ItemState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) requested: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) grant_command: Option<String>,
    pub(super) remedy: String,
}

impl From<&rimz::trust::HeldItemRefusal> for HeldTaskView {
    fn from(refusal: &rimz::trust::HeldItemRefusal) -> Self {
        let held = refusal.held();
        Self {
            item: held.selector(),
            kind: held.kind,
            name: held.name.clone(),
            state: refusal.state(),
            requested: refusal.requested().map(rimz::trust::ItemId::selector),
            reason: refusal.reason().map(str::to_owned),
            grant_command: (refusal.state() != rimz::trust::ItemState::Unreadable)
                .then(|| refusal.grant_command()),
            remedy: refusal.remedy(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct TaskRow {
    name: String,
    section: Section,
    kind: TaskKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    held: Option<HeldTaskView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    condition: Option<rimz::harness::when::ConditionCount>,
    /// Each unread forge key of an unmet condition with its reason.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    unread: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attention: Option<Attention>,
    state: TaskState,
    trigger: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    action: Option<Action>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<Owner>,
    you: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    booked_by: Vec<rimz::agents::LaunchedBy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    running_since: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last: Option<LastRun>,
    #[serde(skip_serializing_if = "Option::is_none")]
    heard: Option<Heard>,
    /// The task's quiet fires, which leave no history row.
    #[serde(skip_serializing_if = "Option::is_none")]
    quiet: Option<run_log::QuietFires>,
    /// The newest fire, read when no fire acted (a canceled run): it still fired.
    #[serde(skip)]
    newest: Option<LoopRunRecord>,
    spend_today_usd: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    workflow_runs: Vec<WorkflowRunRow>,
    #[serde(rename = "capacity_wait", serialize_with = "capacity_wait_json")]
    capacity: Vec<CapacityWaitView>,
    #[serde(skip)]
    head: String,
    #[serde(skip)]
    reason: String,
    #[serde(skip)]
    task: Option<LoadedTask>,
    #[serde(skip)]
    timing: Option<schedule::TaskTiming>,
    /// When each window holding back its unmet condition resets, as a reading shows it.
    #[serde(skip)]
    window_resets: BTreeMap<String, String>,
    #[serde(skip)]
    watcher_pid: Option<u32>,
    #[serde(skip)]
    launch: Option<FireMark>,
    #[serde(skip)]
    status: attention::Status,
    #[serde(skip)]
    open_status: Option<attention::Status>,
    #[serde(skip)]
    fired: bool,
    #[serde(skip)]
    workflow_started_at: Option<Timestamp>,
    #[serde(skip)]
    exit: Option<String>,
}

struct RowContext<'a> {
    reader: &'a attention::RoomReader<'a>,
    clocks_kept: bool,
    stats: Option<&'a run_log::LoopRunStats>,
    zone: &'a jiff::tz::TimeZone,
    now: Timestamp,
}

#[derive(Clone, Serialize)]
pub(super) struct CapacityWaitView {
    pub(super) since: Timestamp,
    gives_up_at: Option<Timestamp>,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    hold: Option<rimz::ids::HoldKind>,
}

impl CapacityWaitView {
    /// The room hold of `run`'s open step `step`; `None` for a step not held by the room.
    fn of_step(
        run: &rimz::store::workflow_run::Record,
        step: &rimz::store::workflow_run::OpenStep,
    ) -> Option<Self> {
        let hold = attention::Hold::of_step(step)?;
        Some(Self {
            since: hold.since,
            gives_up_at: run.give_up(step),
            reason: hold.reason.to_owned(),
            hold: hold.kind,
        })
    }
}

impl CapacityWaitView {
    pub(super) fn text(&self, now: Timestamp) -> String {
        rimz::theme::fmt::held_start(self.since, self.gives_up_at, now)
    }

    pub(super) fn reason(&self) -> &str {
        &self.reason
    }
}

fn capacity_wait_json<S: serde::Serializer>(
    starts: &[CapacityWaitView],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    starts
        .iter()
        .min_by_key(|wait| wait.since)
        .serialize(serializer)
}

/// The room holds of a task's live runs, by the checkout of each run.
pub(super) fn capacity_waits<'a>(
    runs: &'a [rimz::store::workflow_run::Record],
    task: Option<&'a TaskId>,
) -> impl Iterator<Item = (&'a Path, CapacityWaitView)> + 'a {
    attention::capacity_waits(runs, task)
        .filter_map(|(checkout, run, step)| Some((checkout, CapacityWaitView::of_step(run, step)?)))
}

enum LoadScope {
    CallerRoom,
    AllRooms,
}

pub(super) fn room_roots(
    caller_root: Option<&Path>,
) -> Result<std::collections::BTreeSet<PathBuf>> {
    let mut roots = schedule::catalog::discover_task_roots(true)?.active_roots;
    roots.extend(caller_root.map(Path::to_owned));
    Ok(roots)
}

fn load(
    workspace: Option<&rimz::ResolvedWorkspace>,
    scope: LoadScope,
    held_stats: &mut run_log::HeldStats,
) -> Result<ListModel> {
    let caller_root = workspace.map(|workspace| workspace.project_root.clone());
    let roots = match (scope, caller_root.as_ref()) {
        (LoadScope::CallerRoom, Some(root)) => std::collections::BTreeSet::from([root.clone()]),
        _ => room_roots(caller_root.as_deref())?,
    };
    let now = Timestamp::now();
    let config = MachineConfig::load_lenient();
    let now_zoned = now.to_zoned_datetime(config.time_zone());
    let timer_active = std::cell::OnceCell::new();
    let mut rooms = Vec::new();
    let mut warnings = config
        .notices
        .skipped_loop_tasks
        .values()
        .cloned()
        .collect::<Vec<_>>();
    let records = task_record::load().unwrap_or_else(|error| {
        warnings.push(error.to_string());
        std::sync::Arc::default()
    });
    for root in roots {
        let here = caller_root.as_ref() == Some(&root);
        let catalog = match TaskCatalog::load_room(&root) {
            Ok(catalog) => catalog,
            Err(error) if here => return Err(error),
            Err(error) => {
                warnings.push(format!(
                    "cannot load loop tasks in {}: {error:#}",
                    root.display()
                ));
                continue;
            }
        };
        let locks = match RunLocks::list(&root) {
            Ok(locks) => Some(locks),
            Err(error) => {
                warnings.push(format!(
                    "cannot list the loop run locks in {}, so no active run is shown: {error:#}",
                    root.display()
                ));
                None
            }
        };
        let runtime = runtime_for_root(&root);
        let open = runtime.as_ref().is_some_and(fresh_sidebar_present);
        let timer = !open && *timer_active.get_or_init(timer::active);
        let clocks_kept = open || timer;
        let room_stats = held_stats.room_stats(&root, &now_zoned);
        let stats = &room_stats.tasks;
        let state = StatePaths::for_project_root(&root).ok();
        let reader = attention::RoomReader::new(
            &root,
            state.as_ref(),
            runtime.as_ref(),
            &records,
            open,
            &now_zoned,
        )
        .with_timer_active(timer)
        .with_rotated_floor(room_stats.rotated_floor);
        let mut tasks = Vec::new();
        for (name, task) in catalog.visible() {
            if task.entry().resolved_root() != root {
                continue;
            }
            let lock = locks.as_ref().and_then(|locks| match locks.state(name) {
                Ok(RunLockState::Held(holder)) => Some(holder),
                Ok(RunLockState::Available) => None,
                Err(error) => {
                    warnings.push(format!("cannot read the loop run lock of `{name}`, so its active run is not shown: {error:#}"));
                    None
                }
            });
            let reading = reader.evaluate(
                name,
                task,
                attention::TaskInput {
                    stats: stats.get(name),
                    lock,
                },
            );
            let row = TaskRow::from_reading(
                name,
                task,
                reading,
                RowContext {
                    reader: &reader,
                    clocks_kept,
                    stats: stats.get(name),
                    zone: now_zoned.time_zone(),
                    now,
                },
            );
            tasks.push(row);
        }
        if let Some(locks) = locks {
            let names = tasks
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>();
            for (name, holder) in locks.rowless(&names) {
                let history = stats.get(&name);
                tasks.push(TaskRow::rowless(name, InProgress::Locked(holder), history));
            }
        }
        let mut retired = Vec::new();
        for (name, stats) in stats.iter() {
            if tasks.iter().any(|row| &row.name == name)
                || stats.last_kind.map(|(_, kind)| kind) != Some(TaskKind::OneOff)
            {
                continue;
            }
            let Some(last) = stats.last.as_ref() else {
                continue;
            };
            let acting_at = stats.acting.as_ref().map(|acting| acting.record.at);
            // A consumed one-shot whose run still executes is a run in progress, as under its
            // lock.
            let id = records.named_in(&root, name).map(|(id, _)| id);
            if let Some(run) = attention::run_in_progress(None, reader.workflows(), id, acting_at)
                .filter(InProgress::executing)
            {
                tasks.push(TaskRow::rowless(name.clone(), run, Some(stats)));
                continue;
            }
            retired.push(Retired {
                name: name.clone(),
                at: last.at,
                result: last.result,
                checkout: last.checkout.clone(),
            });
        }
        rooms.push(Room {
            root,
            open,
            here,
            spend_today_usd: stats
                .values()
                .fold(0.0, |total, stats| total + stats.spend_today_usd),
            tasks,
            retired,
        });
    }
    rooms.sort_by(|a, b| b.here.cmp(&a.here).then(a.root.cmp(&b.root)));
    Ok(ListModel {
        rooms,
        caller_root,
        now,
        warnings,
        timer_active: timer_active.get().copied().unwrap_or(false),
        theme: config.theme.clone(),
    })
}

impl TaskRow {
    fn owner_class(&self) -> schedule::DeliveryOwner<'_> {
        self.task
            .as_ref()
            .map_or(schedule::DeliveryOwner::Loop(&self.name), |task| {
                schedule::delivery_owner(&self.name, task.entry())
            })
    }

    fn from_reading(
        name: &str,
        task: &LoadedTask,
        reading: attention::TaskReading<Option<RunLockInfo>>,
        context: RowContext<'_>,
    ) -> Self {
        let RowContext {
            reader,
            clocks_kept,
            stats,
            zone,
            now,
        } = context;
        let entry = task.entry();
        let attention::TaskReading {
            id,
            run_dir,
            timing,
            resets,
            attention,
            status,
            open_status,
            fired,
            launch,
            in_progress,
            watcher_pid,
            ..
        } = reading;
        let state = TaskState::observe(
            &timing,
            in_progress.as_ref().is_some_and(InProgress::executing),
            clocks_kept,
        );
        let (head, continuation) = trigger_text(entry, &run_dir, &timing, state, now);
        let action = task.action().ok().map(|action| Action {
            kind: ActionKind::from(action),
            subject: action.subject(),
        });
        let dir = entry.dir.as_ref().map(|_| run_dir.clone());
        let worktree = worktree_name(entry, &run_dir);
        let owner = match schedule::delivery_owner(name, entry) {
            schedule::DeliveryOwner::Team(team) => Some(Owner {
                kind: OwnerKind::Team,
                name: team.to_string(),
            }),
            schedule::DeliveryOwner::Resident(name) => Some(Owner {
                kind: OwnerKind::Loop,
                name: name.to_owned(),
            }),
            schedule::DeliveryOwner::SelfWait | schedule::DeliveryOwner::Loop(_) => None,
        };
        let (attention, reason) = match attention {
            Some((cause, reason)) => (Some(cause), reason),
            None => (None, String::new()),
        };
        let section = if attention.is_some() {
            Section::NeedsYou
        } else {
            match task.kind() {
                TaskKind::Routine => Section::Routine,
                TaskKind::WakeUp => Section::WakeUps,
                TaskKind::OneOff if fired => Section::Done,
                TaskKind::OneOff => Section::Waiting,
            }
        };
        let workflows = reader.workflows();
        let capacity = capacity_waits(workflows, id.as_ref())
            .map(|(_, wait)| wait)
            .collect();
        let workflow_runs = if id.as_ref().is_some_and(|id| {
            workflows
                .iter()
                .any(|run| run.ended.is_none() && attention::started_by(run, id))
        }) {
            WorkflowRunRow::of_task(workflows, id.as_ref(), &reader.step_agents(), now)
        } else {
            Vec::new()
        };
        let workflow_started_at = id.as_ref().and_then(|id| {
            workflows
                .iter()
                .filter(|run| {
                    run.parent_run.is_none()
                        && attention::started_by(run, id)
                        && since_wait_armed(Some(task), run.created_at)
                })
                .map(|run| run.created_at)
                .max()
        });
        let mut row = Self {
            name: name.into(),
            section,
            kind: task.kind(),
            source: Some(task.source().label()),
            held: task.held().map(HeldTaskView::from),
            condition: timing.condition_count().filter(|_| !entry.each_worktree),
            unread: timing.unread().clone(),
            attention,
            state,
            trigger: [head.as_str(), continuation.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
            label: entry.label.clone(),
            action,
            dir,
            worktree,
            owner,
            you: false,
            booked_by: entry.booked_by.clone(),
            next_at: timing.next_timestamp(),
            running_since: running_since(in_progress.as_ref()),
            last: None,
            heard: None,
            newest: None,
            spend_today_usd: 0.0,
            workflow_runs,
            capacity,
            head,
            reason,
            task: Some(task.clone()),
            window_resets: wake_view::reset_minutes(&resets, zone),
            timing: Some(timing),
            watcher_pid,
            quiet: None,
            launch,
            status,
            open_status,
            fired,
            workflow_started_at,
            exit: None,
        };
        row.set_stats(stats);
        row
    }

    pub(super) fn subscription_last(
        task: &LoadedTask,
        stats: Option<&run_log::LoopRunStats>,
        now: &jiff::ZonedDateTime,
    ) -> String {
        let last = stats
            .and_then(|stats| stats.acting.as_ref())
            .filter(|acting| since_wait_armed(Some(task), acting.record.at))
            .map(LastRun::from);
        let heard = stats
            .and_then(|stats| stats.heard.as_ref())
            .filter(|heard| since_wait_armed(Some(task), heard.at))
            .map(Heard::from);
        let newest = stats
            .and_then(|stats| stats.last.as_ref())
            .filter(|newest| since_wait_armed(Some(task), newest.at));
        let exit = last
            .as_ref()
            .and_then(|last| render::record_exit(&last.record));
        last_run_text(
            last.as_ref(),
            newest,
            heard.as_ref(),
            task.action().ok().map(ActionKind::from),
            exit.as_deref(),
            now.timestamp(),
        )
        .unwrap_or_else(|| "never fired".into())
    }

    /// A row for a run in progress no catalog row claims: a held run lock, or a consumed
    /// one-shot's executing run.
    fn rowless(
        name: String,
        in_progress: InProgress<Option<RunLockInfo>>,
        stats: Option<&run_log::LoopRunStats>,
    ) -> Self {
        let mut row = Self {
            name,
            section: Section::Done,
            kind: TaskKind::OneOff,
            source: None,
            held: None,
            condition: None,
            unread: BTreeMap::new(),
            attention: None,
            state: TaskState::Running,
            trigger: "one-shot fired".into(),
            label: None,
            action: None,
            dir: None,
            worktree: None,
            owner: None,
            you: false,
            booked_by: Vec::new(),
            next_at: None,
            running_since: running_since(Some(&in_progress)),
            last: None,
            heard: None,
            newest: None,
            spend_today_usd: 0.0,
            workflow_runs: Vec::new(),
            capacity: Vec::new(),
            head: "one-shot fired".into(),
            reason: String::new(),
            task: None,
            timing: None,
            window_resets: BTreeMap::new(),
            watcher_pid: None,
            quiet: None,
            launch: None,
            status: attention::Status::Running,
            open_status: None,
            fired: matches!(in_progress, InProgress::Run { .. }),
            workflow_started_at: None,
            exit: None,
        };
        row.set_stats(stats);
        row
    }

    fn set_stats(&mut self, stats: Option<&run_log::LoopRunStats>) {
        let Some(stats) = stats else {
            return;
        };
        self.spend_today_usd = stats.spend_today_usd;
        self.quiet = stats.quiet.clone();
        self.last = stats
            .acting
            .as_ref()
            .filter(|acting| since_wait_armed(self.task.as_ref(), acting.record.at))
            .map(LastRun::from);
        self.newest = stats
            .last
            .clone()
            .filter(|newest| since_wait_armed(self.task.as_ref(), newest.at));
        self.exit = self
            .last
            .as_ref()
            .and_then(|last| render::record_exit(&last.record));
        self.heard = stats
            .heard
            .as_ref()
            .filter(|heard| since_wait_armed(self.task.as_ref(), heard.at))
            .map(Heard::from);
    }

    fn state_text(&self, now: Timestamp) -> String {
        let count = self.self_clearing_count();
        if self.state == TaskState::Running {
            return render::in_flight_text(self.running_since, count, now);
        }
        if count > 0 {
            return format!("○ {count} held");
        }
        if self.attention == Some(Attention::Held) {
            return self.reason.clone();
        }
        if self.state == TaskState::WaitsForRoom {
            return self.state.label().into();
        }
        let Some(timing) = &self.timing else {
            return "—".into();
        };
        if let Some(text) = TaskState::held_text(&timing.state(), now) {
            return text;
        }
        match timing.state() {
            schedule::TaskTimingState::Due(_) => "due".into(),
            schedule::TaskTimingState::Upcoming(next) => ui::until_label(next, now),
            schedule::TaskTimingState::Listening { .. }
            | schedule::TaskTimingState::Watching { .. } => self.head.clone(),
            state => wake_view::with_resets(state, &self.window_resets)
                .condition_label_with(timing.unread())
                .unwrap_or_else(|| "—".into()),
        }
    }

    fn self_clearing_count(&self) -> usize {
        self.capacity
            .iter()
            .filter(|wait| !wait.hold.is_some_and(|kind| kind.needs_fix()))
            .count()
    }

    fn last_started_at(&self) -> Option<Timestamp> {
        let plain = |at| LastStart {
            at,
            took: None,
            checkout: None,
        };
        last_started(LastStartInputs {
            quiet: self.quiet.as_ref().map(|quiet| plain(quiet.last.at)),
            acting: self.last.as_ref().map(|last| plain(last.at)),
            newest_record: self
                .newest
                .as_ref()
                .map(|record| (record.result, plain(record.at))),
            workflow: self.workflow_started_at.map(plain),
            launch: self.launch.as_ref().map(|launch| launch.at),
            running_since: self.running_since,
        })
        .map(|start| start.at)
    }
}

/// When the running run started: the lock holder's start, or an executing lock-free run's
/// creation.
fn running_since(in_progress: Option<&InProgress<Option<RunLockInfo>>>) -> Option<Timestamp> {
    match in_progress? {
        InProgress::Locked(holder) => holder.map(|holder| holder.started_at),
        InProgress::Run {
            since,
            executing: true,
        } => Some(*since),
        InProgress::Run { .. } => None,
    }
}

fn since_wait_armed(task: Option<&LoadedTask>, at: Timestamp) -> bool {
    attention::since_wait_armed(task.map(LoadedTask::entry), at)
}

fn last_run_text(
    last: Option<&LastRun>,
    newest: Option<&LoopRunRecord>,
    heard: Option<&Heard>,
    action: Option<ActionKind>,
    exit: Option<&str>,
    now: Timestamp,
) -> Option<String> {
    let Some(last) = last else {
        if let Some(newest) = newest {
            return Some(newest_fire_text(newest, now));
        }
        return heard.map(|heard| {
            format!(
                "never fired · heard {} {}",
                heard.signal,
                ui::rel_age(heard.at, now)
            )
        });
    };
    let mut text = acting_run_text(last, exit, now);
    if last.ok && last.streak > 1 && action != Some(ActionKind::Wake) {
        text.push_str(&format!(" · {} in a row", last.streak));
    }
    Some(text)
}

/// A fire whose outcome joins no streak, such as a canceled run.
fn newest_fire_text(newest: &LoopRunRecord, now: Timestamp) -> String {
    format!(
        "{} {} {}",
        render::loop_result_mark(newest.result).glyph,
        newest.result.label(),
        ui::rel_age(newest.at, now)
    )
}

fn acting_run_text(last: &LastRun, exit: Option<&str>, now: Timestamp) -> String {
    if last.ok {
        format!("✓ {}", ui::rel_age(last.at, now))
    } else {
        format!(
            "✗ failed {}{}",
            ui::rel_age(last.at, now),
            exit.map(|exit| format!(" · exit {exit}"))
                .unwrap_or_default()
        )
    }
}

/// A finished fire's result as a run state: the state's own word where one says the same thing,
/// else the result's label.
fn result_state(result: LoopRunResult) -> &'static str {
    match result {
        LoopRunResult::Completed => "done",
        LoopRunResult::Failed => "failed",
        LoopRunResult::Canceled => "canceled",
        result => result.label(),
    }
}

/// One ledgered or live workflow run, shared by list, show, and checkout joins.
#[derive(Serialize)]
pub(super) struct WorkflowRunRow {
    pub(super) id: rimz::ids::WorkflowRunId,
    pub(super) checkout: PathBuf,
    pub(super) state: &'static str,
    /// The step the row names: the one waiting on the user, else the oldest open step.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) step: String,
    pub(super) since: Timestamp,
    /// `asking` while the named step waits on the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) text: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    terminal_at: Option<Timestamp>,
    #[serde(skip)]
    pub(super) created_at: Timestamp,
    #[serde(skip)]
    pub(super) live: bool,
    #[serde(skip)]
    pub(super) has_record: bool,
    #[serde(skip)]
    pub(super) command: Option<String>,
    #[serde(skip)]
    pub(super) child: bool,
    #[serde(skip)]
    pub(super) duration_ms: Option<u64>,
}

impl WorkflowRunRow {
    /// The task's runs its record marks, then its other runs of the room, newest ended first.
    pub(super) fn for_show(
        records: &[rimz::store::workflow_run::Record],
        task: Option<(&TaskId, &task_record::TaskRecord)>,
        agents: &rimz::store::workflow_run::StepAgents<'_>,
        now: Timestamp,
    ) -> Vec<Self> {
        let mut runs = Vec::new();
        let marks = task.into_iter().flat_map(|(_, record)| record.marks.iter());
        for (checkout, launch, run) in
            marks.filter_map(|(checkout, launch)| Some((checkout, launch, launch.run.as_ref()?)))
        {
            if runs.iter().any(|listed: &Self| listed.id == *run) {
                continue;
            }
            runs.push(
                records
                    .iter()
                    .find(|record| record.id == *run)
                    .map(|record| Self::of_record(record, agents, now))
                    .unwrap_or_else(|| Self {
                        id: run.clone(),
                        checkout: checkout.clone(),
                        state: launch.result.map_or("gone", result_state),
                        step: String::new(),
                        since: launch.at,
                        reason: None,
                        text: None,
                        detail: String::new(),
                        terminal_at: None,
                        created_at: launch.at,
                        live: false,
                        has_record: false,
                        command: None,
                        child: false,
                        duration_ms: None,
                    }),
            );
        }
        let mut others = records
            .iter()
            .filter(|record| task.is_some_and(|(id, _)| attention::started_by(record, id)))
            .filter(|record| !runs.iter().any(|listed| listed.id == record.id))
            .map(|record| Self::of_record(record, agents, now))
            .collect::<Vec<_>>();
        others.sort_by_key(|run| run.finished_at().map(std::cmp::Reverse));
        runs.extend(others);
        runs
    }

    /// When a finished or gone run ended, as far as its row knows; `None` while live.
    pub(super) fn finished_at(&self) -> Option<Timestamp> {
        (!self.live).then(|| self.terminal_at.unwrap_or(self.since))
    }

    /// The live runs a fire of `task` started.
    pub(super) fn of_task(
        records: &[rimz::store::workflow_run::Record],
        task: Option<&TaskId>,
        agents: &rimz::store::workflow_run::StepAgents<'_>,
        now: Timestamp,
    ) -> Vec<Self> {
        records
            .iter()
            .filter(|record| {
                record.ended.is_none()
                    && task.is_some_and(|task| attention::started_by(record, task))
            })
            .map(|record| Self::of_record(record, agents, now))
            .collect()
    }

    pub(super) fn of_record(
        record: &rimz::store::workflow_run::Record,
        agents: &rimz::store::workflow_run::StepAgents<'_>,
        now: Timestamp,
    ) -> Self {
        let waiting = rimz::store::workflow_run::waits_on_user(record, agents);
        let step = waiting
            .and_then(|step| record.open.get(&step))
            .or_else(|| record.open.values().min_by_key(|step| step.opened));
        let ended = record.ended.as_ref();
        let detail = match ended.map(|ended| &ended.ending) {
            Some(rimz::store::workflow_run::Ending::Failed { reason, .. }) => ui::one_line(reason),
            Some(_) => String::new(),
            None => format!(
                "{} open step(s) · started {} ago",
                record.open.len(),
                elapsed(record.created_at, now)
            ),
        };
        Self {
            id: record.id.clone(),
            checkout: record.checkout.clone(),
            state: record.state(),
            step: step.map_or_else(String::new, |step| format!("step {}", step.number)),
            since: ended.map_or_else(
                || step.map_or(record.created_at, |step| step.opened),
                |ended| ended.at,
            ),
            reason: waiting.map(|_| "asking"),
            text: step.map(|step| step.summary.clone()),
            detail,
            terminal_at: ended.map(|ended| ended.at),
            created_at: record.created_at,
            live: ended.is_none(),
            has_record: true,
            command: None,
            child: record.parent_run.is_some(),
            duration_ms: ended.map(|ended| {
                u64::try_from(ended.at.duration_since(record.created_at).as_millis()).unwrap_or(0)
            }),
        }
    }

    pub(super) fn named(&mut self, command: String) {
        self.command = Some(command);
    }

    /// The id's tail: for a table cell, where the whole id would crowd out the columns after
    /// it. `loop show --json` carries the whole id.
    pub(super) fn short_name(&self) -> &str {
        self.id.short()
    }
}

fn elapsed(at: Timestamp, now: Timestamp) -> String {
    ui::age_label(now.duration_since(at).as_secs().max(0) as u64)
}

fn trigger_text(
    entry: &TaskEntry,
    run_dir: &Path,
    timing: &schedule::TaskTiming,
    state: TaskState,
    now: Timestamp,
) -> (String, String) {
    let mut head = match timing.parsed() {
        Ok(parsed) => match &parsed.trigger {
            Trigger::Signal { selector, matches } => {
                let mut parts = vec![format!("on {selector}")];
                parts.extend(
                    matches
                        .iter()
                        .filter(|(key, value)| {
                            !(key.as_str() == "path" && run_dir == Path::new(value))
                        })
                        .map(|(key, value)| format!("{key}={value}")),
                );
                parts.join(" · ")
            }
            Trigger::Condition { expr, .. } => format!("when {expr}"),
            Trigger::Watch(WatchSpec::Command(_)) => "on command exit".into(),
            Trigger::Schedule(_) => {
                let mut head = parsed.describe();
                if state == TaskState::WaitsForRoom {
                    head.push_str(&format!(" · {}", state.label()));
                }
                head
            }
        },
        Err(schedule::ScheduleErr::Refused(_)) => "refused row".into(),
        Err(_)
            if matches!(
                timing.state(),
                schedule::TaskTimingState::Blocked(refusal)
                    if refusal.state() == rimz::trust::ItemState::Unreadable
                        && refusal.requested().is_none()
            ) =>
        {
            "unreadable".into()
        }
        Err(_) => "invalid trigger".into(),
    };
    if let Some(label) = &entry.label {
        head.push_str(&format!(" · {label}"));
    }
    if let ArmState::Paused(until) = timing.arm_state()
        && let Some(text) = TaskState::held_text(&schedule::TaskTimingState::Paused(until), now)
    {
        head.push_str(&format!(" · {text}"));
    }
    let mut continuation = Vec::new();
    if let Some(hold) = &entry.hold {
        continuation.push(format!("for {hold}"));
    }
    if entry.each_worktree {
        continuation.push("each worktree".into());
    }
    (head, continuation.join(" · "))
}
