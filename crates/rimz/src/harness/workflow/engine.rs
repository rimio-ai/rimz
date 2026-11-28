use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use serde_json::json;

use super::definition::Parsed;
use super::{AttemptHost, Observation, Occupancy, OccupancyPolicy, ScopeRoots};
use super::{Definition, Kind, Node, SpecErr, Target, script, spec, state::Transition};
use crate::disk::lock::WorkspaceLock;
use crate::disk::paths::{StatePaths, WorkflowPaths};
use crate::harness::signal::{
    Signal, SignalResolution, default_signal_match_key, resolve_subscription,
};
use crate::harness::throttle::{self};
use crate::harness::when::{WhenExpr, WindowReadings};
use crate::ids::WorkflowRunId;
use crate::store::workflow::{
    self, AttemptKind, AttemptOutcome, EndCause, Ending, Host, JournalEntry, JournalEvent,
    LiveAttempt, ParkReason, RunFire, RunOrigin, RunRecord, RunState, Scope, ScopeKind,
};

mod accounting;
mod fit;
mod rest;
mod runs;

pub(crate) use runs::join_report;

#[derive(Debug, thiserror::Error)]
pub enum WorkflowErr {
    #[error("workflow {workflow} already has run {shown} for {}", scope.display())]
    Exists {
        run: WorkflowRunId,
        /// The existing run as an agent reads it (`RunNames::shown`).
        shown: String,
        workflow: String,
        scope: std::path::PathBuf,
        task: Option<String>,
        kind: ScopeKind,
    },
    #[error(transparent)]
    Store(#[from] workflow::WorkflowStoreErr),
    #[error(transparent)]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error(transparent)]
    Spec(#[from] super::SpecErr),
    #[error(transparent)]
    Atomic(#[from] crate::disk::atomic::AtomicErr),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Time(#[from] crate::utils::time::TimeInputErr),
    #[error(transparent)]
    Throttle(#[from] throttle::ThrottleError),
    #[error("{0}")]
    Refused(String),
    /// A `resume --at` to a step that has spent its visits, which would fail at once.
    #[error(
        "{step} has used {used} of {max} visits; grant it more with `rimz workflow extend` first"
    )]
    SpentVisits { step: String, used: u64, max: u64 },
    #[error("no room at {}; run `rimz start` there first", .0.display())]
    NoRoom(std::path::PathBuf),
    #[error(
        "workflow run refused: it would start at workflow depth {depth}, past this machine's \
         `[agents] max-workflow-depth` of {limit}; nothing was created. Do not retry it from \
         here; a person can raise the limit with `rimz config set agents.max-workflow-depth <N>`"
    )]
    TooDeep { depth: u32, limit: u8 },
}

type Result<T> = std::result::Result<T, WorkflowErr>;

impl From<super::Inadmissible> for WorkflowErr {
    fn from(error: super::Inadmissible) -> Self {
        match error {
            super::Inadmissible::Unreadable(error) => Self::Spec(error),
            super::Inadmissible::Refused(errors) => Self::Refused(errors),
        }
    }
}

mod agent;

/// Where a new run's definition comes from, with the `fire` its briefs name.
pub enum DefinitionSource<'a> {
    /// A deployed workflow directory; its basename names the run.
    Deployed {
        dir: &'a Path,
        task: Option<String>,
        loop_fire: Option<crate::ids::FireId>,
        fire: Option<RunFire>,
        fire_facts: Option<serde_json::Value>,
    },
    /// A loop task's compiled definition, sealed into the run's own root and named for the task.
    Inline {
        task: String,
        loop_fire: crate::ids::FireId,
        definition: InlineDefinition,
        fire: Option<RunFire>,
        fire_facts: Option<serde_json::Value>,
    },
}

/// Refuses a start's input that is not a string `outcome` with, when given, a `key` a run's key
/// decodes (a string or an integer).
pub fn check_start_input(
    input: &serde_json::Map<String, serde_json::Value>,
) -> std::result::Result<(), String> {
    if !input
        .get("outcome")
        .is_some_and(serde_json::Value::is_string)
    {
        return Err("expected an object with a string `outcome`".into());
    }
    if let Some(key) = input.get("key")
        && serde_json::from_value::<workflow::Key>(key.clone()).is_err()
    {
        return Err("expected a `key` that is a string or an integer".into());
    }
    Ok(())
}

/// The arguments a start gives its run, whatever started it.
#[derive(Clone, Debug, Default)]
pub struct StartArgs {
    /// The run's give-up time, for a capacity wait at a step without `admission.give-up`.
    pub give_up: Option<spec::When>,
    /// The run's deadline, in place of the definition's `[workflow].deadline`.
    pub deadline: Option<spec::When>,
    pub capacity: workflow::StartCapacity,
    /// The node the run starts at, in place of the definition's `start`.
    pub at: Option<String>,
    /// The start node's input, as a route would have handed it on, with its `key` the run's.
    pub input: Option<serde_json::Map<String, serde_json::Value>>,
    /// The run is a try: it ends at its start node's first route ([`RunRecord::once`]).
    pub once: bool,
    /// Who started the run and how deep it sits ([`starting`]); a loop task's run has none.
    pub starting: Starting,
    /// `--detach`: an agent starter is told nothing when the run ends.
    pub detach: bool,
    /// The id a `runs` step reserved for the run before it existed, in place of a new one.
    pub id: Option<WorkflowRunId>,
    /// A `runs` step starts the run, which owes that step its report.
    pub join: bool,
}

/// What starts a run and its depth on the launch path, resolved before anything is created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Starting {
    pub starter: Option<workflow::RunStarter>,
    pub depth: u32,
}

impl Default for Starting {
    fn default() -> Self {
        Self {
            starter: None,
            depth: 1,
        }
    }
}

impl Starting {
    /// Refuse a start whose depth would pass `limit`, `[agents] max-workflow-depth`.
    pub fn admit(&self, limit: u8) -> Result<()> {
        if self.depth > u32::from(limit) {
            return Err(WorkflowErr::TooDeep {
                depth: self.depth,
                limit,
            });
        }
        Ok(())
    }
}

/// Who starts a run from `enclosing`, the run `RIMZ_WORKFLOW_RUN` names, `agent`, the
/// calling agent's row, and `hosted`, whether this process descends from a run's command step
/// or check (`RIMZ_WORKFLOW_NODE`, which the host stamps on those children and every agent
/// launch clears). A loop shell task's own command run starts nothing on the launch path: no
/// starter and depth 1. A hosted process never names an agent, since an advance and its
/// children can inherit an agent pane's variables (a kept agent's hook spawns advances): the
/// enclosing run starts it, at its node, one deeper. Otherwise a living agent starts it and is
/// owed the report, pinned to a run or not (a kept step agent whose pin was cleared, while its
/// run lives or after it ended), one deeper than the workflow its automation names. With no
/// agent, the enclosing run starts it.
pub fn starting(
    enclosing: Option<&RunRecord>,
    agent: Option<&crate::agents::AgentState>,
    hosted: bool,
) -> Starting {
    let agent_start = |agent: &crate::agents::AgentState| Starting {
        starter: Some(workflow::RunStarter::Agent {
            kind: agent.kind.clone(),
            launch: agent
                .launch_id
                .clone()
                .unwrap_or_else(|| agent.agent_id.clone()),
        }),
        depth: agent
            .automation
            .as_ref()
            .map_or(0, crate::agents::Automation::workflow_depth)
            + 1,
    };
    match (enclosing, agent) {
        (Some(run), _) if run.origin == RunOrigin::Inline => Starting::default(),
        (None, _) if hosted => Starting::default(),
        (_, Some(agent)) if !hosted => agent_start(agent),
        (Some(run), _) => Starting {
            starter: Some(workflow::RunStarter::Run {
                run: run.id.clone(),
                node: run.node.clone(),
            }),
            depth: run.depth + 1,
        },
        (None, _) => Starting::default(),
    }
}

/// What a workflow task's fire hands the `rimz workflow run` it spawns, as
/// `--loop-fire-json`: the run that command starts is the task's own, reported to it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TaskStart {
    /// The task's name at the fire, for briefs and display.
    pub task: String,
    pub loop_fire: crate::ids::FireId,
    pub fire: RunFire,
    /// The launch facts the fire seals into the run for its report row.
    pub fire_facts: serde_json::Value,
    /// Whether the fire was made by hand (`rimz loop fire`).
    pub manual: bool,
}

impl TaskStart {
    /// The status a task's `rimz workflow run` exits with when a live run in its checkout
    /// refuses it, after printing that run's id, which the fire records as `overlapped` naming
    /// the run; beside the budget skip's 125.
    pub const OVERLAP_EXIT_CODE: i32 = 122;
}

/// The detached `rimz workflow advance` a start or restart spawned.
#[derive(Clone, Debug)]
pub struct Advance {
    pid: u32,
    start: Option<String>,
}

impl Advance {
    /// Whether the spawned advance is still running; without a start token to rule out pid
    /// reuse it reads as gone.
    pub fn is_running(&self) -> bool {
        self.start
            .as_deref()
            .is_some_and(|start| crate::proc::process_is_live(self.pid, Some(start)))
    }
}

/// Definition text plus the files it names by relative path, written beside it.
pub struct InlineDefinition {
    pub text: String,
    pub assets: BTreeMap<String, Vec<u8>>,
}

pub fn create(
    state: &StatePaths,
    source: DefinitionSource<'_>,
    roots: ScopeRoots,
    prompt: impl FnOnce() -> std::result::Result<Option<String>, String>,
    manual: bool,
    args: StartArgs,
) -> Result<(RunRecord, Advance)> {
    let roots = canonical(roots)?;
    let start = run_start(&source)?;
    // A run already holding the scope wins before the definition or the
    // prompt is read, so an edit to either mid-run reads as a skip.
    start.refuse_existing(state, &roots, args.once)?;
    let prompt = prompt().map_err(WorkflowErr::Refused)?;
    let id = args.id.clone().unwrap_or_default();
    let paths = state.workflow(&id);
    // A deployed run reads its directory live, so nothing is copied; an inline run's generated
    // text exists nowhere else, so its own root keeps it.
    let sealed = match source {
        DefinitionSource::Deployed { .. } => Ok(start),
        DefinitionSource::Inline { definition, .. } => {
            workflow::seal_definition(&paths.definition, &definition.text, &definition.assets)
                .map_err(WorkflowErr::from)
                .and_then(|()| Ok(paths.definition.canonicalize()?))
                .map(|spec_dir| RunStart { spec_dir, ..start })
        }
    };
    let published = sealed.and_then(|start| publish(state, id, start, roots, prompt, manual, args));
    if published.is_err() {
        // Nothing was published, so the run's root has no record to keep it.
        let _ = std::fs::remove_dir_all(&paths.home);
    }
    let record = published?;
    let advance = spawn(&record)?;
    Ok((record, advance))
}

/// Refuses a start whose scope a live run already holds, as `create` would, before anything
/// is created or read beyond the run records. A checkout that does not exist yet has no run
/// holding it.
pub fn refuse_overlap(
    state: &StatePaths,
    source: &DefinitionSource<'_>,
    roots: ScopeRoots,
    once: bool,
) -> Result<()> {
    if !roots.checkout.exists() {
        return Ok(());
    }
    run_start(source)?.refuse_existing(state, &canonical(roots)?, once)
}

fn canonical(roots: ScopeRoots) -> Result<ScopeRoots> {
    Ok(ScopeRoots {
        checkout: roots.checkout.canonicalize()?,
        project: roots.project.canonicalize()?,
    })
}

/// The identity a run from `source` starts with.
fn run_start(source: &DefinitionSource<'_>) -> Result<RunStart> {
    Ok(match source {
        DefinitionSource::Deployed {
            dir,
            task,
            loop_fire,
            fire,
            fire_facts,
        } => {
            // The recorded path keeps the links it was given through, so a pack workflow's stays
            // on the pack's entry link across its updates.
            let name = super::directory_name(dir)
                .ok_or_else(|| WorkflowErr::Refused("workflow directory needs a name".into()))?;
            RunStart {
                origin: RunOrigin::Deployed,
                name,
                task: task.clone(),
                loop_fire: loop_fire.clone(),
                spec_dir: std::path::absolute(dir)?,
                fire: fire.clone(),
                fire_facts: fire_facts.clone(),
            }
        }
        DefinitionSource::Inline {
            task,
            loop_fire,
            fire,
            fire_facts,
            ..
        } => RunStart {
            origin: RunOrigin::Inline,
            name: task.clone(),
            task: Some(task.clone()),
            loop_fire: Some(loop_fire.clone()),
            spec_dir: std::path::PathBuf::new(),
            fire: fire.clone(),
            fire_facts: fire_facts.clone(),
        },
    })
}

/// A run's identity before its record exists.
struct RunStart {
    origin: RunOrigin,
    name: String,
    task: Option<String>,
    loop_fire: Option<crate::ids::FireId>,
    spec_dir: std::path::PathBuf,
    fire: Option<RunFire>,
    fire_facts: Option<serde_json::Value>,
}

impl RunStart {
    fn refuse_existing(&self, state: &StatePaths, roots: &ScopeRoots, once: bool) -> Result<()> {
        refuse_existing(
            state,
            self.origin,
            &self.name,
            (self.origin == RunOrigin::Deployed).then_some(self.spec_dir.as_path()),
            self.loop_fire
                .as_ref()
                .filter(|_| self.task.is_some())
                .map(crate::ids::FireId::task)
                .as_ref(),
            roots,
            once,
        )
    }
}

/// Validate the definition at `start.spec_dir` and publish the run's record.
fn publish(
    state: &StatePaths,
    id: WorkflowRunId,
    start: RunStart,
    roots: ScopeRoots,
    prompt: Option<String>,
    manual: bool,
    args: StartArgs,
) -> Result<RunRecord> {
    let bytes = std::fs::read(crate::disk::paths::workflow_spec_file(&start.spec_dir))?;
    let spec =
        spec::parse(std::str::from_utf8(&bytes).map_err(|e| WorkflowErr::Refused(e.to_string()))?)?;
    let spec = super::validate::admit_parsed(
        &start.spec_dir,
        &start.name,
        spec,
        &agent_definitions(),
        Some(&roots.project),
    )?;
    let scope = Scope {
        kind: spec.scope(),
        path: roots.path(spec.scope()).to_path_buf(),
    };
    // An agent or a message needs the room, and so does a loop task's run, whose advance finds
    // it through the room's record; a hand-started run of checks and scripts runs without one.
    let in_room = spec
        .steps()
        .any(|(_, step)| matches!(step.kind(), Some(Kind::Agent(_) | Kind::Message(_))))
        || spec
            .checks()
            .any(|(_, check)| matches!(check.kind(), Some(Kind::Judge(_))));
    let room = crate::workspace::record::read(&state.workspace_record).is_ok();
    // A deployed run in a room keeps its notes and history; a loop task's run of checks fires too
    // often to keep a folder each time.
    let keeps_notes = in_room || (start.origin == RunOrigin::Deployed && room);
    if (in_room || start.task.is_some()) && !room {
        return Err(WorkflowErr::NoRoom(roots.project.clone()));
    }
    let now = Timestamp::now();
    let zone = crate::config::MachineConfig::load_time_zone_lenient();
    let at = |when: spec::When| when.resolve(now, &zone).map_err(WorkflowErr::Refused);
    let deadline = match args.deadline {
        Some(when) => Some(when),
        None => spec
            .deadline()
            .map(spec::parse_when)
            .transpose()
            .map_err(WorkflowErr::Refused)?,
    };
    let node = match &args.at {
        Some(node) if spec.node(node).is_none() => {
            return Err(WorkflowErr::Refused(format!(
                "unknown workflow node {node}"
            )));
        }
        Some(node) => node.clone(),
        None => spec.start().to_owned(),
    };
    let placed = args.at.is_some() || args.input.is_some();
    let input = args.input.map(serde_json::Value::Object);
    let mut record = RunRecord {
        version: workflow::VERSION,
        id,
        origin: start.origin,
        workflow: start.name,
        report: if start.task.is_some()
            || matches!(
                args.starting.starter,
                Some(workflow::RunStarter::Agent { .. })
            ) && !args.detach
            || args.join
                && matches!(
                    args.starting.starter,
                    Some(workflow::RunStarter::Run { .. })
                ) {
            workflow::ReportMark::Owed
        } else {
            workflow::ReportMark::None
        },
        starter: args.starting.starter.clone(),
        report_message: None,
        depth: args.starting.depth,
        task: start.task,
        loop_fire: start.loop_fire,
        manual,
        once: args.once,
        spec_dir: (start.origin == RunOrigin::Deployed).then_some(start.spec_dir),
        prompt,
        scope,
        give_up: args.give_up.map(at).transpose()?,
        capacity: args.capacity,
        fire: start.fire,
        project_root: roots.project.clone(),
        created_at: now,
        notes: None,
        state: RunState::Active,
        park: None,
        key: input
            .as_ref()
            .and_then(|input| input.get("key"))
            .and_then(|key| serde_json::from_value(key.clone()).ok()),
        input: input.clone(),
        node,
        entered_at: now,
        recheck_at: None,
        wait: None,
        visits: BTreeMap::new(),
        key_visits: BTreeMap::new(),
        visit_grants: BTreeMap::new(),
        deadline: deadline.map(at).transpose()?,
        deadline_fired: false,
        next_seq: 1,
        attempt: None,
        held: None,
        restart: None,
        prev_attempt: None,
        terminal_at: None,
        outcome: None,
        joined: Vec::new(),
        abandoned: Vec::new(),
        launch_retry: false,
        engaged: Some(false),
        fire_facts: start.fire_facts,
        stranded: false,
    };
    let guard = Commit::acquire(state, None)?;
    // A run stamped with a fire but started by hand (no task) is no task's own.
    let task = record
        .loop_fire
        .as_ref()
        .filter(|_| record.task.is_some())
        .map(crate::ids::FireId::task);
    refuse_existing(
        state,
        record.origin,
        &record.workflow,
        record.spec_dir.as_deref(),
        task.as_ref(),
        &roots,
        record.once,
    )?;
    if keeps_notes {
        record.notes = Some(crate::store::notes::allocate(
            state,
            crate::store::notes::Kind::Workflow {
                workflow: record.workflow.clone(),
                run: record.id.clone(),
            },
            &record.scope.path,
            record.created_at,
        )?);
    }
    workflow::initialize(state, &record, &guard)?;
    if placed {
        let entry = JournalEntry {
            seq: None,
            at: now,
            node: record.node.clone(),
            event: JournalEvent::Start { input },
        };
        workflow::append(&state.workflow(&record.id), &entry, &guard)?;
    }
    Ok(record)
}

/// The machine's agent definitions, as admission reads them.
fn agent_definitions() -> crate::config::definitions::LoadedDefinitions {
    let machine = crate::config::MachineConfig::load_lenient();
    crate::config::definitions::load(
        &crate::disk::paths::agents_home(),
        crate::config::definitions::SkillCheck::Skip,
        &machine.agents.commands,
        &crate::config::MachineConfig::config_path(),
        &machine.tiers,
        machine.harness.auto_compact_default(),
    )
}

/// A live run blocks a new one on the same scope when it shares the new run's origin and either
/// its name or its real definition directory, so two links to one directory are one workflow,
/// or its task, so a task cannot dodge overlap by changing what it runs. A try (`once`) never
/// blocks and is never blocked.
fn refuse_existing(
    state: &StatePaths,
    origin: RunOrigin,
    name: &str,
    definition: Option<&Path>,
    task: Option<&crate::ids::TaskId>,
    roots: &ScopeRoots,
    once: bool,
) -> Result<()> {
    if once {
        return Ok(());
    }
    match workflow::live_runs(state)?.into_iter().find(|r| {
        !r.state.is_terminal()
            && !r.once
            && r.scope.path == roots.path(r.scope.kind)
            && ((r.origin == origin
                && (r.workflow == name
                    || definition
                        .zip(r.spec_dir.as_deref())
                        .is_some_and(|(new, live)| super::deployed::same_directory(new, live))))
                || task.is_some_and(|task| r.ran_for(task)))
    }) {
        Some(existing) => Err(WorkflowErr::Exists {
            shown: workflow::RunNames::new(state).shown(&existing.id),
            run: existing.id,
            workflow: existing.workflow,
            scope: existing.scope.path,
            task: existing.task,
            kind: existing.scope.kind,
        }),
        None => Ok(()),
    }
}

fn spawn_args(record: &RunRecord) -> Vec<std::ffi::OsString> {
    super::advance_args(
        &record.project_root,
        Some(&record.id),
        None,
        crate::harness::hook_drain::frame_event_id().as_ref(),
    )
}

/// Name the applying hook frame so this advance does not wait on its own wake before the
/// drainer publishes the applied cursor. Advances outside a frame carry no ingress id.
fn spawn(record: &RunRecord) -> Result<Advance> {
    let pid = crate::child_process::spawn_detached_reaped(
        crate::proc::rimz_exe(),
        |command| {
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;

                // The advance must survive closing the pane that woke it.
                command.process_group(0);
            }
            // A task's run carries neither its firer's lane nor its agent identity.
            if record.task.is_some() {
                command.env_remove(crate::workspace::ENV_CHANNEL);
                for (key, _) in std::env::vars_os()
                    .filter(|(key, _)| key.as_encoded_bytes().starts_with(b"RIMZ_AGENT_"))
                {
                    command.env_remove(key);
                }
            }
            command.args(spawn_args(record));
            Ok(())
        },
        "workflow advance",
    )?;
    Ok(Advance {
        pid,
        start: crate::proc::process_start_token(pid),
    })
}

/// The workspace lock over a run's writes, and the edges those writes commit: once the lock is
/// released, each write that changed the run's node, its state, or whether it needs a person is
/// handed to the host, which fires its signals and may take the lock itself.
pub(super) struct Commit<'h> {
    /// Held from `acquire` until the drop, which releases it before the host hears anything.
    lock: Option<WorkspaceLock>,
    host: Option<&'h dyn AttemptHost>,
    edges: std::cell::RefCell<Vec<(RunRecord, RunRecord)>>,
}

impl<'h> Commit<'h> {
    /// Take the workspace lock. A write under a hostless lock hands no edge on.
    pub(super) fn acquire(state: &StatePaths, host: Option<&'h dyn AttemptHost>) -> Result<Self> {
        Ok(Self {
            lock: Some(WorkspaceLock::acquire(&state.workspace_lock)?),
            host,
            edges: std::cell::RefCell::new(Vec::new()),
        })
    }

    fn committed(&self, before: RunRecord, after: &RunRecord) {
        if before.node != after.node
            || before.state != after.state
            || before.needs_you() != after.needs_you()
        {
            self.edges.borrow_mut().push((before, after.clone()));
        }
    }
}

impl std::ops::Deref for Commit<'_> {
    type Target = WorkspaceLock;

    fn deref(&self) -> &WorkspaceLock {
        // Only the drop takes the lock out.
        self.lock
            .as_ref()
            .expect("the commit holds its lock until dropped")
    }
}

impl Drop for Commit<'_> {
    fn drop(&mut self) {
        drop(self.lock.take());
        let Some(host) = self.host else {
            return;
        };
        for (before, after) in self.edges.take() {
            host.committed(&before, &after);
        }
    }
}

fn persist(t: &mut Transition<'_>, guard: &Commit<'_>) -> Result<()> {
    let before = guard.host.and_then(|_| workflow::load(t.paths).ok());
    t.record.version = workflow::VERSION;
    let latched = t.record.engaged == Some(false) && engages(&t.record);
    if latched {
        t.record.engaged = Some(true);
    }
    if t.record.state != RunState::Active {
        t.record.restart = None;
    }
    if !t.record.state.is_terminal() {
        t.record.outcome = None;
    } else if t.record.outcome.is_none() {
        // The terminal write never waits on its outcome's inputs: without the journal the
        // outcome says what the record alone does, the ending its state names.
        let journal = match workflow::journal(t.paths) {
            Ok(mut journal) => {
                journal.extend(t.entries.iter().cloned());
                journal
            }
            Err(error) => {
                tracing::warn!(
                    path = %t.paths.journal.display(), %error,
                    "workflow journal unreadable; the run's outcome carries no cost or reason"
                );
                Vec::new()
            }
        };
        let acted = entered_act(readable(t.spec), &t.record);
        let mut ended = outcome(&t.record, &journal, acted);
        ended.quiet = t.record.state == RunState::Done && t.record.engaged == Some(false);
        t.record.outcome = Some(ended);
    }
    for entry in &t.entries {
        workflow::append(t.paths, entry, guard)?;
    }
    workflow::write(t.paths, &t.record, guard)?;
    if let Some(before) = before {
        guard.committed(before, &t.record);
    }
    accounting::transition(t, latched);
    Ok(())
}

/// Whether the record's live attempts start more than a script or a command: an agent, a judge,
/// a team, a child workflow, or a message.
fn engages(record: &RunRecord) -> bool {
    record
        .attempt
        .iter()
        .chain(record.held.as_ref().map(|held| &held.attempt))
        .any(|attempt| attempt.kind != AttemptKind::Script || attempt.message.is_some())
}

/// How a terminal run ended, read from its whole journal: the decision that ended it, its summed
/// cost, and why a failed run's last attempt ended.
pub(super) fn outcome(
    record: &RunRecord,
    journal: &[JournalEntry],
    acted: bool,
) -> workflow::RunOutcome {
    let ending = match record.state {
        RunState::Done if record.once => workflow::RunEnding::Tried,
        RunState::Done => workflow::RunEnding::Done,
        RunState::Canceled => workflow::RunEnding::Canceled,
        _ => failure(journal),
    };
    let mut costs = journal
        .iter()
        .filter_map(|entry| match entry.event {
            JournalEvent::Attempt { cost_usd, .. } | JournalEvent::Evaluation { cost_usd, .. } => {
                cost_usd
            }
            _ => None,
        })
        .peekable();
    let cost_usd = costs
        .peek()
        .is_some()
        .then(|| costs.fold(0.0, |sum, cost| sum + cost));
    let reason = matches!(ending, workflow::RunEnding::Failed)
        .then(|| {
            journal.iter().rev().find_map(|entry| match &entry.event {
                JournalEvent::Attempt { reason, .. } => reason.clone(),
                JournalEvent::Route { input, .. } => input["reason"].as_str().map(str::to_owned),
                JournalEvent::Evaluation {
                    outcome, object, ..
                } if outcome == "fault" => object["reason"].as_str().map(str::to_owned),
                _ => None,
            })
        })
        .flatten();
    workflow::RunOutcome {
        ending,
        cost_usd,
        acted,
        reason,
        quiet: false,
    }
}

/// Why a failed run failed: its last route was an agent step's expired capacity wait, or not.
/// A start that can never fit (`never_fits`) is a configuration refusal, so it fails like any
/// other failure. A newer route of another cause, a newer attempt, or an engine fault (a
/// misfit's) ends the run for its own reason, so the scan stops there.
fn failure(journal: &[JournalEntry]) -> workflow::RunEnding {
    let capacity = journal.iter().rev().find_map(|entry| match &entry.event {
        JournalEvent::Route { outcome, input } => Some((outcome == "capacity").then_some(input)),
        JournalEvent::Attempt { .. } => Some(None),
        JournalEvent::Evaluation {
            origin: workflow::EvaluationOrigin::Engine,
            outcome,
            ..
        } if outcome == "fault" => Some(None),
        _ => None,
    });
    if let Some(Some(input)) = capacity
        && input["detail"]["never_fits"] != true
    {
        return workflow::RunEnding::CapacityGaveUp {
            waited_ms: input["detail"]["waited_ms"].as_u64().unwrap_or(0),
            reason: input["reason"].as_str().map(str::to_owned),
        };
    }
    workflow::RunEnding::Failed
}

/// Whether the run entered an agent, message or runs step, read against its definition; a
/// definition that no longer reads counts any visited step.
fn acted(paths: &WorkflowPaths, record: &RunRecord) -> bool {
    entered_act(
        spec::load(&record.definition_dir(paths)).ok().as_ref(),
        record,
    )
}

/// `spec`, unless it is the empty definition an ending that reads only the record stands in
/// for one that cannot be read: a definition that reads has at least its start node.
fn readable(spec: &Definition) -> Option<&Definition> {
    (spec.steps().next().is_some() || spec.checks().next().is_some()).then_some(spec)
}

/// Whether the run entered an agent, message or runs step of `spec`; with no definition to read
/// it by, whether it visited any step.
pub(super) fn entered_act(spec: Option<&Definition>, record: &RunRecord) -> bool {
    let Some(spec) = spec else {
        return !record.visits.is_empty();
    };
    record.visits.keys().any(|step| {
        matches!(
            spec.step_kind(step),
            Some(Kind::Agent(_) | Kind::Message(_) | Kind::Runs(_))
        )
    })
}

fn window_wait(
    window: &Parsed<WhenExpr, SpecErr>,
    scope: &Path,
    provider: &crate::ids::AgentKind,
    account: Option<&crate::ids::LoginName>,
    windows: &WindowReadings<'_>,
) -> Result<Option<String>> {
    let expr = window.value().map_err(SpecErr::clone)?;
    let verdict =
        crate::harness::when::evaluate(expr, scope, None, Some(provider), account, windows);
    Ok((verdict.truth != Some(true))
        .then(|| expr.blocking_evidence(&verdict).replacen("window.", "", 1)))
}

/// The start groups an agent launch admits, by kind and account, which an attempt host's
/// `start_groups` resolves through. A step's `account` pins every cell, so availability routing
/// is skipped, as the launcher does for a pinned login.
pub fn launch_groups(
    record: &RunRecord,
    agent: &str,
    account: Option<&crate::ids::LoginName>,
) -> Result<Vec<throttle::StartGroup>> {
    let workspace = crate::workspace::WorkspaceResolver::resolve(
        &record.scope.path,
        Some(record.project_root.clone()),
    )
    .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
    let state = StatePaths::for_project_root(&record.project_root)
        .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
    let runtime = crate::disk::paths::RuntimePaths::for_state(&state)
        .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
    let resolved = (|| -> anyhow::Result<_> {
        let machine = crate::config::MachineConfig::load_lenient();
        let effective = crate::config::effective::load(&machine, &workspace.project_root)?;
        let mut selection = crate::config::Selection::new(&machine.tiers);
        if account.is_none() {
            let availability = crate::harness::plan::LaunchAvailability::read(
                &runtime,
                &state,
                &machine,
                Timestamp::now(),
            );
            selection =
                selection.availability(move |kind, model| availability.unavailable(kind, model));
        }
        Ok(crate::harness::plan::resolve_launch(
            &effective,
            crate::config::effective::ProfileScope::Agents,
            &machine.agents.commands,
            Some(agent),
            &selection,
        )?)
    })()
    .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
    let mut groups: Vec<throttle::StartGroup> = Vec::new();
    for cell in resolved.layout.agent_cells() {
        let requested = account.or(cell.launch.login.as_ref()).cloned().map_or(
            crate::store::writer::LaunchLogin::RoomDefault,
            crate::store::writer::LaunchLogin::Pinned,
        );
        let login = crate::harness::task_login::task_login(&requested, &cell.kind, &runtime)
            .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
        let account = login.as_ref().map(|login| login.name().clone());
        match groups
            .iter_mut()
            .find(|group| group.kind == cell.kind && group.account == account)
        {
            Some(group) => group.agents += 1,
            None => groups.push(throttle::StartGroup {
                kind: cell.kind.clone(),
                account,
                agents: 1,
            }),
        }
    }
    Ok(groups)
}

/// The reason the launcher's budget gate would refuse launching `groups` now: the room's and
/// each group's account dollar budgets, which every launch path reads. The provider window gate
/// needs a binding only a prepared launch resolves, so the launch itself answers for it.
pub fn budget_refusal(
    record: &RunRecord,
    groups: &[throttle::StartGroup],
) -> Result<Option<String>> {
    let state = StatePaths::for_project_root(&record.project_root)
        .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
    let runtime = crate::disk::paths::RuntimePaths::for_state(&state)
        .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
    let machine = crate::config::MachineConfig::load_lenient();
    let now = Timestamp::now();
    Ok(first_refusal(groups, |login| {
        crate::harness::budget::scope_gate(&runtime, &state, login, &machine, now)
    }))
}

/// The first refusal `gate` gives a group's login, in launch order; a group with no resolved
/// account reads the room's budget alone.
fn first_refusal(
    groups: &[throttle::StartGroup],
    gate: impl Fn(Option<&crate::ids::LoginKey>) -> Option<String>,
) -> Option<String> {
    groups.iter().find_map(|group| {
        let login = group.account.clone().map(|name| crate::ids::LoginKey {
            kind: group.kind.clone(),
            name,
        });
        gate(login.as_ref())
    })
}

fn window_wait_for_groups(
    record: &RunRecord,
    groups: &[throttle::StartGroup],
    window: &Parsed<WhenExpr, SpecErr>,
    windows: &WindowReadings<'_>,
) -> Result<Option<String>> {
    for group in groups {
        if let Some(detail) = window_wait(
            window,
            &record.scope.path,
            &group.kind,
            group.account.as_ref(),
            windows,
        )? {
            return Ok(Some(detail));
        }
    }
    Ok(None)
}

enum Decision {
    Stop,
    Again,
    Evaluate(Box<RunRecord>),
    Launch(Box<agent::Launch>),
    End(Box<RunRecord>),
    Push(Box<RunRecord>),
    Message(Box<Notice>),
    Admit(Box<(u64, String, throttle::Run)>),
    Runs(Box<RunRecord>),
}

#[derive(Default)]
struct Admission {
    capacity: Option<(
        u64,
        String,
        std::result::Result<throttle::Attempt, throttle::ThrottleError>,
    )>,
}

/// The run's record, or none once its home has left the live directory. A run moves to the
/// finished directory only after it ends, so a late callback treats a missing home as a run that
/// ended: it changes nothing and cleans up what it started.
fn reload(paths: &WorkflowPaths) -> Result<Option<RunRecord>> {
    match workflow::load(paths) {
        Ok(record) => Ok(Some(record)),
        Err(workflow::WorkflowStoreErr::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// What an engine read of a run's definition found.
enum Read {
    Admitted(Box<Definition>),
    /// An inline definition this RimZ cannot read: no later read can either, so the run ends.
    Unparsable(String),
}

/// An advance's reads of its run's definition, admitted against the machine's agent
/// definitions, which it loads once.
struct Reader {
    definitions: crate::config::definitions::LoadedDefinitions,
}

impl Reader {
    fn new() -> Self {
        Self {
            definitions: agent_definitions(),
        }
    }

    /// The run's definition as admission reads it now. A definition admission refuses, and a
    /// deployed one that does not read, is an error: the advance writes nothing, and the run
    /// waits for the file to be fixed.
    fn read(&self, paths: &WorkflowPaths, record: &RunRecord) -> Result<Read> {
        let dir = record.definition_dir(paths);
        let spec = match spec::load(&dir) {
            Ok(spec) => spec,
            Err(error) if record.origin == RunOrigin::Inline => {
                return Ok(Read::Unparsable(format!(
                    "this RimZ cannot read the definition generated at the fire: {error}"
                )));
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Read::Admitted(Box::new(self.admit(paths, record, spec)?)))
    }

    /// The run's definition admitted as an advance admits it, for a command that must refuse
    /// before it changes the run: one that does not read is refused too, inline or deployed.
    fn admitted(&self, paths: &WorkflowPaths, record: &RunRecord) -> Result<Definition> {
        self.admit(paths, record, spec::load(&record.definition_dir(paths))?)
    }

    /// Admit `spec`, already parsed from the run's definition.
    fn admit(
        &self,
        paths: &WorkflowPaths,
        record: &RunRecord,
        spec: Definition,
    ) -> Result<Definition> {
        Ok(super::validate::admit_parsed(
            &record.definition_dir(paths),
            &record.workflow,
            spec,
            &self.definitions,
            Some(&record.project_root),
        )?)
    }

    /// The definition read again after a hosted child exits, or `None` when that read fails.
    fn reread(&self, paths: &WorkflowPaths, record: &RunRecord) -> Option<Definition> {
        match self.read(paths, record) {
            Ok(Read::Admitted(spec)) => Some(*spec),
            Ok(Read::Unparsable(_)) | Err(_) => None,
        }
    }
}

/// End a live run whose inline definition this RimZ cannot read.
fn fail_unreadable(
    state: &StatePaths,
    paths: &WorkflowPaths,
    host: &dyn AttemptHost,
    reason: String,
) -> Result<()> {
    let guard = Commit::acquire(state, Some(host))?;
    let Some(record) = reload(paths)? else {
        return Ok(());
    };
    if record.state.is_terminal() {
        return Ok(());
    }
    let spec = Definition::empty();
    let t = Transition {
        record,
        spec: &spec,
        paths,
        now: Timestamp::now(),
        entries: Vec::new(),
    };
    let closing = fit::Closing::Fail(reason);
    fit::close(state, paths, t, guard, host, closing)
}

pub fn advance(state: &StatePaths, id: &WorkflowRunId, host: &dyn AttemptHost) -> Result<()> {
    let runtime = crate::disk::paths::RuntimePaths::for_state(state)
        .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
    let paths = state.workflow(id);
    let Some(record) = reload(&paths)? else {
        return Ok(());
    };
    if record.state.is_terminal() {
        return Ok(());
    }
    let reader = Reader::new();
    let mut seen = BTreeSet::new();
    let mut admission = Admission::default();
    loop {
        // Each step reads the definition as it is now, admitted as a start admits it.
        let spec = match reader.read(&paths, &record)? {
            Read::Admitted(spec) => *spec,
            Read::Unparsable(reason) => return fail_unreadable(state, &paths, host, reason),
        };
        let windows = WindowReadings::new(Some(&runtime), Timestamp::now());
        let decision = prepare(
            state,
            &paths,
            &spec,
            &mut seen,
            host,
            &windows,
            &mut admission,
        )?;
        let record = match decision {
            Decision::Stop => return Ok(()),
            Decision::Again => continue,
            Decision::Evaluate(record) => record,
            Decision::Admit(request) => {
                let (seq, node, run) = *request;
                let config = crate::config::MachineConfig::load_lenient();
                admission.capacity = Some((
                    seq,
                    node,
                    throttle::check_group_size(&config.throttle, &run)
                        .and_then(|()| throttle::try_admit(&config.throttle, &run)),
                ));
                #[cfg(feature = "testkit")]
                crate::testkit::rendezvous("RIMZ_TEST_WORKFLOW_ADMISSION_GATE");
                continue;
            }
            Decision::Launch(launch) => {
                if agent::launch(state, &paths, &spec, *launch, host)? {
                    continue;
                }
                return Ok(());
            }
            Decision::Push(record) => {
                if rest::push(state, &paths, &spec, &record, host)? {
                    continue;
                }
                return Ok(());
            }
            Decision::End(record) => {
                if agent::finish(state, &paths, &spec, &record, host, None)? {
                    continue;
                }
                return Ok(());
            }
            Decision::Message(notice) => {
                if message_step(state, &paths, &spec, *notice, host)? {
                    continue;
                }
                return Ok(());
            }
            Decision::Runs(record) => {
                if runs::start(state, &paths, &spec, &record, &reader, host)? {
                    continue;
                }
                return Ok(());
            }
        };
        // prepare publishes an attempt before returning Evaluate.
        let seq = record
            .attempt
            .as_ref()
            .expect("prepared evaluation has an attempt")
            .seq;
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_WORKFLOW_CONTEXT_GATE");
        if spec.step(&record.node).is_some() {
            if command_step(state, &paths, &spec, &record, &reader, host)? {
                continue;
            }
            return Ok(());
        }
        let reread = || reader.reread(&paths, &record);
        let result = script::evaluate(state, &paths, &script::Live::new(&spec, &reread), &record);
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_WORKFLOW_RESULT_GATE");
        let fresh = reader.reread(&paths, &record);
        let spec = fresh.as_ref().unwrap_or(&spec);
        let guard = Commit::acquire(state, Some(host))?;
        let Some(current) = reload(&paths)? else {
            return Ok(());
        };
        let mut t = Transition {
            record: current,
            spec,
            paths: &paths,
            now: Timestamp::now(),
            entries: Vec::new(),
        };
        if !t.current(seq) {
            return Ok(());
        }
        if let Some(reason) = fit::misfit(spec, &t.record) {
            let closing = fit::Closing::Fail(reason);
            return fit::close(state, &paths, t, guard, host, closing);
        }
        let mut recheck_woken = false;
        if !t.bound_after(result.interrupt == Some(script::Interrupt::Timeout))? {
            let woken = t
                .record
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.woken);
            if let (Err(reason), Some(Kind::Script(_)), Some(cause)) = (
                &result.object,
                spec.check_kind(&record.node),
                result.failure,
            ) {
                let reason = reason.clone();
                t.check_failure(seq, Some(cause), reason, result.detail, result.stderr_tail)?;
            } else {
                t.finish_check(seq, result.object, result.detail, result.stderr_tail)?;
            }
            if woken && let Some(wait) = &mut t.record.wait {
                wait.recheck_at = None;
                t.record.recheck_at = None;
                seen.remove(&record.node);
                recheck_woken = true;
            }
        }
        persist(&mut t, &guard)?;
        if t.record.state != RunState::Active
            || (t.record.wait.is_some() && !recheck_woken && !rest::has_pending_verdict(&t.record))
        {
            return Ok(());
        }
    }
}

/// Run a command step's child, then settle its result against the definition read after the
/// child exits, or the one it started under when that read fails. A rule about how a hosted
/// attempt settles binds every settler, not only this reap and relock: another advance through
/// `Transition::bound`, and `cancel`. Its test holds the host at the
/// `RIMZ_TEST_WORKFLOW_RESULT_GATE` rendezvous and runs a second advance between the reap and
/// the relock, as `tests/integration/workflow/commands.rs::exited_command` does.
fn command_step(
    state: &StatePaths,
    paths: &WorkflowPaths,
    spec: &Definition,
    record: &RunRecord,
    reader: &Reader,
    host: &dyn AttemptHost,
) -> Result<bool> {
    let reread = || reader.reread(paths, record);
    let (result, interrupt) = script::execute_step(
        state,
        paths,
        &script::Live::new(spec, &reread),
        record,
        || accounting::step(record, None),
    );
    let head_end = super::head(&record.scope.path);
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_WORKFLOW_RESULT_GATE");
    let fresh = reader.reread(paths, record);
    let spec = fresh.as_ref().unwrap_or(spec);
    let guard = Commit::acquire(state, Some(host))?;
    let Some(current) = reload(paths)? else {
        return Ok(false);
    };
    let mut t = Transition {
        record: current,
        spec,
        paths,
        now: Timestamp::now(),
        entries: Vec::new(),
    };
    // prepare publishes every attempt before command execution.
    let seq = record.attempt.as_ref().expect("prepared command step").seq;
    if !t.current(seq) {
        return Ok(false);
    }
    if let Some(reason) = fit::misfit(spec, &t.record) {
        let closing = fit::Closing::Fail(reason);
        fit::close(state, paths, t, guard, host, closing)?;
        return Ok(false);
    }
    let (mut outcome, code, reason, interrupted) = match result {
        Ok(output) if !output.interrupted() => (
            if output.passed() {
                AttemptOutcome::Ended
            } else {
                AttemptOutcome::Died
            },
            output.code(),
            (!output.passed()).then(|| {
                output.code().map_or_else(
                    || "killed by signal".into(),
                    |code| format!("exited {code}"),
                )
            }),
            false,
        ),
        Ok(_) | Err(script::ChildError::Interrupted) => {
            (AttemptOutcome::Canceled, None, None, true)
        }
        Err(script::ChildError::Failed(reason)) => {
            (AttemptOutcome::Died, None, Some(reason), false)
        }
    };
    // A timeout is the one the poll that killed the child read; the deadline is the record's now.
    let cause = if !interrupted {
        EndCause::Lifecycle
    } else if !t.record.deadline_fired && t.record.deadline.is_some_and(|at| at <= t.now) {
        EndCause::Deadline
    } else if interrupt == Some(script::Interrupt::Timeout) {
        outcome = AttemptOutcome::Timeout;
        EndCause::Timeout
    } else {
        EndCause::Lifecycle
    };
    t.finish_script(
        Ending {
            outcome,
            cause,
            route: None,
            reason: None,
        },
        code,
        head_end,
        reason,
    )?;
    persist(&mut t, &guard)?;
    Ok(t.record.state == RunState::Active)
}

/// A published message attempt, ready to queue its notice off-lock.
struct Notice {
    record: RunRecord,
    seq: u64,
    target: String,
    session: Option<crate::ids::AgentSessionId>,
    message: crate::ids::MessageId,
    text: std::result::Result<String, String>,
}

impl Notice {
    /// The send for the record's live message attempt, or `None` when it is not one.
    fn of(
        record: RunRecord,
        spec: &Definition,
        text: std::result::Result<String, String>,
    ) -> Option<Self> {
        let attempt = record.attempt.as_ref()?;
        let step = spec.step(&attempt.node)?;
        let Some(Kind::Message(target)) = step.kind() else {
            return None;
        };
        Some(Self {
            seq: attempt.seq,
            message: attempt.message.clone()?,
            target: target.into(),
            session: step.session().cloned(),
            record,
            text,
        })
    }

    /// The WAIT notice body: the run's line, then the step's composed prompt.
    fn text(
        state: &StatePaths,
        record: &RunRecord,
        paths: &WorkflowPaths,
        step: &Node,
        digests: &mut BTreeMap<String, String>,
    ) -> std::result::Result<String, String> {
        let id = workflow::RunNames::new(state).shown(&record.id);
        let header = format!(
            "Workflow `{}` step `{}` sends you this message (run {id}; `rimz {}`).",
            record.workflow,
            record.node,
            workflow::workflow_command("show", &id, &[]),
        );
        let prompt =
            agent::compose(record, paths, step, digests).map_err(|error| error.to_string())?;
        Ok(if prompt.is_empty() {
            header
        } else {
            format!("{header}\n\n{prompt}")
        })
    }
}

/// The notice of a live message attempt whose host died before settling it: once another
/// ending settles the attempt, no host is left to withdraw it.
fn orphaned_notice(record: &RunRecord) -> Option<crate::ids::MessageId> {
    let attempt = record.attempt.as_ref()?;
    if crate::proc::process_is_live(attempt.host.pid, attempt.host.start.as_deref()) {
        return None;
    }
    attempt.message.clone()
}

/// Queue a message step's notice, then follow `then`, or `on.undelivered` when no one agent took it.
fn message_step(
    state: &StatePaths,
    paths: &WorkflowPaths,
    spec: &Definition,
    notice: Notice,
    host: &dyn AttemptHost,
) -> Result<bool> {
    let result = match notice.text {
        Ok(text) => host.message(
            &notice.record.scope.path,
            &notice.target,
            notice.session.as_ref(),
            &notice.message,
            &text,
        )?,
        Err(reason) => Err(reason),
    };
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_WORKFLOW_RESULT_GATE");
    let guard = Commit::acquire(state, Some(host))?;
    let current = reload(paths)?;
    let moved = current.is_none();
    let mut t = Transition {
        record: current.unwrap_or_else(|| notice.record.clone()),
        spec,
        paths,
        now: Timestamp::now(),
        entries: Vec::new(),
    };
    if moved || !t.current(notice.seq) {
        // A lost host's retry delivers under the same id, so only another ending withdraws it;
        // a run that has left the live directory keeps its journal in the finished one.
        let journal = match workflow::find(state, &notice.record.id)? {
            Some(found) => workflow::journal(&found.paths)?,
            None => Vec::new(),
        };
        let delivered = journal.iter().any(|entry| {
            entry.seq == Some(notice.seq)
                && matches!(
                    entry.event,
                    JournalEvent::Attempt {
                        outcome: AttemptOutcome::Ended,
                        ..
                    }
                )
        });
        drop(guard);
        if result.is_ok() && !delivered {
            host.retire(&notice.message)?;
        }
        return Ok(false);
    }
    let handle = result.as_ref().ok().cloned();
    match result {
        Ok(handle) => t.finish_message(AttemptOutcome::Ended, Some(handle), None)?,
        Err(reason) => t.finish_message(AttemptOutcome::Died, None, Some(reason))?,
    }
    persist(&mut t, &guard)?;
    accounting::step(&notice.record, handle);
    Ok(t.record.state == RunState::Active)
}

/// Publish the next attempt under the lock, or the wait or failure that holds it. Every read
/// before a launch (a window, the budget) takes the start groups resolved once through
/// `AttemptHost::start_groups`, and a new read takes them too rather than resolving the launch
/// again; only a resumed session resolves again, on the room's current account.
fn prepare(
    state: &StatePaths,
    paths: &WorkflowPaths,
    spec: &Definition,
    seen: &mut BTreeSet<String>,
    host: &dyn AttemptHost,
    windows: &WindowReadings<'_>,
    admission: &mut Admission,
) -> Result<Decision> {
    let guard = Commit::acquire(state, Some(host))?;
    let Some(current) = reload(paths)? else {
        return Ok(Decision::Stop);
    };
    let mut t = Transition {
        record: current,
        spec,
        paths,
        now: Timestamp::now(),
        entries: Vec::new(),
    };
    if t.record.state != RunState::Active {
        return Ok(Decision::Stop);
    }
    if !t.record.abandoned.is_empty() {
        let abandoned = t.record.abandoned.clone();
        drop(guard);
        agent::stop_abandoned(state, paths, spec, host, &abandoned)?;
        return Ok(Decision::Again);
    }
    if let Some(reason) = fit::misfit(spec, &t.record) {
        let closing = fit::Closing::Fail(reason);
        fit::close(state, paths, t, guard, host, closing)?;
        return Ok(Decision::Stop);
    }
    if admission
        .capacity
        .as_ref()
        .is_some_and(|(seq, node, _)| *seq != t.record.next_seq || *node != t.record.node)
    {
        admission.capacity = None;
    }
    if t.record.held.is_some()
        && let Some(decision) = rest::prepare(&mut t, host, &guard, seen)?
    {
        return Ok(decision);
    }
    if t.record
        .attempt
        .as_ref()
        .is_some_and(|a| a.kind.owns_agent())
    {
        return agent::prepare_end(&mut t, host, &guard);
    }
    // A join whose every ending is stored settles as the join, whatever bound passed since.
    if t.record
        .attempt
        .as_ref()
        .is_some_and(|attempt| attempt.kind == AttemptKind::Workflow && runs::joined(attempt))
    {
        return runs::prepare(state, &mut t, &guard);
    }
    let orphan = orphaned_notice(&t.record);
    if t.bound()? {
        admission.capacity = None;
        persist(&mut t, &guard)?;
        drop(guard);
        if let Some(message) = orphan {
            host.retire(&message)?;
        }
        return Ok(
            if t.record.state != RunState::Active
                || (t.record.wait.is_some() && !rest::has_pending_verdict(&t.record))
            {
                Decision::Stop
            } else {
                Decision::Again
            },
        );
    }
    if t.record
        .attempt
        .as_ref()
        .is_some_and(|attempt| attempt.kind == AttemptKind::Workflow)
    {
        return runs::prepare(state, &mut t, &guard);
    }
    if let Some(attempt) = &t.record.attempt {
        if crate::proc::process_is_live(attempt.host.pid, attempt.host.start.as_deref()) {
            return Ok(Decision::Stop);
        }
        if attempt.message.is_some()
            && let Some(step) = spec.step(&t.record.node)
        {
            // A lost message host re-sends under the same id, which the queue takes once.
            let mut digests = BTreeMap::new();
            let text = Notice::text(state, &t.record, paths, step, &mut digests);
            let attempt = t.record.attempt.as_mut().expect("live message attempt");
            attempt.host = agent::identity();
            attempt.digests = digests;
            persist(&mut t, &guard)?;
            return Ok(
                Notice::of(t.record, spec, text).map_or(Decision::Again, |notice| {
                    Decision::Message(Box::new(notice))
                }),
            );
        }
        let reason = format!("lost command-step host {}", attempt.host.pid);
        // A lost step host leaves its child group running; a check's is abandoned below.
        if spec.step(&t.record.node).is_some() {
            t.kill_child();
        }
        t.finish_script(
            Ending {
                outcome: AttemptOutcome::Died,
                cause: EndCause::Lifecycle,
                route: None,
                reason: None,
            },
            None,
            None,
            Some(reason),
        )?;
        persist(&mut t, &guard)?;
        return Ok(Decision::Again);
    }
    if t.record.recheck_at.is_some_and(|at| at > t.now)
        && !t.record.wait.as_ref().is_some_and(|wait| wait.is_hold())
    {
        if t.record.held.is_none()
            && let Some(wait) = &mut t.record.wait
        {
            wait.last = t.now;
            wait.count += 1;
        }
        persist(&mut t, &guard)?;
        return Ok(Decision::Stop);
    }
    let mut launch_error = None;
    let mut evict = None;
    // The one capacity decision: a waiting start fails on an admission it cannot take and
    // waits at a hold; a skipped start launches past either and records it on the attempt. A
    // start too wide for a machine cap fails either way, as a `capacity` that never fits.
    let waits = t.record.capacity == workflow::StartCapacity::Wait;
    if let Some(step) = spec.step(&t.record.node) {
        if let Some((visits, max)) = step.tripped_visit_bound(&t.record) {
            if !seen.insert(t.record.node.clone()) {
                return Ok(Decision::Stop);
            }
            let route = t.visits_failure(visits, max);
            t.route(&Target::parse(&route.target), route.object, route.reason)?;
            admission.capacity = None;
            persist(&mut t, &guard)?;
            return Ok(Decision::Again);
        }
        if let Some(Kind::Agent(agent)) = spec.step_kind(&t.record.node) {
            if let Some((_, _, Err(reason))) = &admission.capacity
                && waits
                && !queue_lock_timed_out(reason)
                && !matches!(reason, throttle::ThrottleError::Oversized { .. })
            {
                launch_error = Some(reason.to_string());
            }
            let groups = match host.start_groups(&t.record, agent, step.account()) {
                Ok(groups) => groups,
                Err(error) => {
                    launch_error = Some(error.to_string());
                    Vec::new()
                }
            };
            if launch_error.is_none()
                && let Some(window) = step.window()
                && let Some(detail) = window_wait_for_groups(&t.record, &groups, window, windows)?
            {
                t.step_wait("window", Some(detail));
                persist(&mut t, &guard)?;
                return Ok(Decision::Stop);
            }
            // A resumed session runs on the room's current account, as the host launches it.
            let resumes = t
                .record
                .restart
                .as_ref()
                .is_some_and(|r| r.resume.is_some());
            let resumed = (launch_error.is_none() && resumes && step.account().is_some())
                .then(|| host.start_groups(&t.record, agent, None))
                .transpose()?;
            if launch_error.is_none()
                && let Some(reason) =
                    host.budget_refusal(&t.record, resumed.as_deref().unwrap_or(&groups))?
            {
                t.step_wait("budget", Some(reason));
                persist(&mut t, &guard)?;
                return Ok(Decision::Stop);
            }
            if launch_error.is_none() && step.occupancy() != Some(OccupancyPolicy::Share) {
                // A step launched into a named worktree occupies that checkout, not the run's.
                let destination = destination(&t.record, step)?;
                let beside = t.record.owed_starter().cloned();
                let occupancy =
                    host.occupancy(&destination, &t.record.project_root, beside.as_ref())?;
                if let Some((wait, occupants)) = occupancy_wait(&occupancy, step) {
                    t.step_wait(wait, occupants);
                    persist(&mut t, &guard)?;
                    return Ok(Decision::Stop);
                }
                // An occupant can arrive while the launch is prepared, so the host reads again.
                evict = Some(super::Eviction {
                    checkout: destination,
                    project_root: t.record.project_root.clone(),
                    beside,
                });
            }
            t.now = Timestamp::now();
            if launch_error.is_none()
                && let Some(decision) = prepare_capacity(
                    &mut t,
                    step,
                    groups,
                    admission,
                    &guard,
                    waits,
                    host.machine_gated(),
                )?
            {
                return Ok(decision);
            }
        }
    } else if let Some(node) = spec.check(&t.record.node) {
        let judge = match node.kind() {
            Some(Kind::Judge(profile)) => Some(profile),
            _ => None,
        };
        // A judge whose start cannot resolve fails `died` at its launch, as a step does.
        let groups = match judge.map(|profile| host.start_groups(&t.record, profile, None)) {
            Some(Ok(groups)) => Some(groups),
            Some(Err(error)) => {
                launch_error = Some(error.to_string());
                None
            }
            None => None,
        };
        if let (Some(window), Some(groups)) = (node.window(), &groups)
            && let Some(detail) = window_wait_for_groups(&t.record, groups, window, windows)?
        {
            t.step_wait("window", Some(detail));
            persist(&mut t, &guard)?;
            return Ok(Decision::Stop);
        }
        if let Some(groups) = &groups
            && let Some(reason) = host.budget_refusal(&t.record, groups)?
        {
            t.step_wait("budget", Some(reason));
            persist(&mut t, &guard)?;
            return Ok(Decision::Stop);
        }
        // A judge launches past its window and budget, or again after a launch that started
        // nothing; any other check's `budget` is an answer it waits on.
        if t.record.wait.as_ref().is_some_and(|wait| {
            (node.window().is_some() && wait.outcome == "window")
                || wait.outcome == "retry"
                || (judge.is_some() && wait.outcome == "budget")
        }) {
            t.close_wait();
        }
        if !seen.insert(t.record.node.clone()) {
            return Ok(Decision::Stop);
        }
    } else {
        return Err(WorkflowErr::Refused(format!(
            "unknown workflow node {}",
            t.record.node
        )));
    }
    let step = spec.step(&t.record.node);
    let step_kind = step.and_then(Node::kind);
    let agent_step = step.filter(|_| matches!(step_kind, Some(Kind::Agent(_))));
    let started = match step_kind {
        Some(Kind::Runs(entries)) => Some(entries),
        _ => None,
    };
    let kind = if agent_step.is_some() {
        AttemptKind::Agent
    } else if started.is_some() {
        AttemptKind::Workflow
    } else if step.is_some() {
        AttemptKind::Script
    } else {
        match spec.check_kind(&t.record.node) {
            Some(Kind::Judge(_)) => AttemptKind::Judge,
            Some(Kind::Sleep(_)) => AttemptKind::Script,
            _ => AttemptKind::Script,
        }
    };
    // A trust wait belongs to the agent or judge launch that rechecks it (`agent::launch`); a
    // node an edit or a move left launching neither ends it here.
    if agent_step.is_none()
        && kind != AttemptKind::Judge
        && t.record
            .wait
            .as_ref()
            .is_some_and(|wait| wait.outcome == "trust")
    {
        t.close_wait();
    }
    let mut digests = BTreeMap::new();
    let prompt = if let Some(step) = agent_step {
        Some(agent::compose(&t.record, paths, step, &mut digests))
    } else if kind == AttemptKind::Judge {
        Some(agent::compose_judge(&t.record, paths, spec, &mut digests))
    } else {
        None
    }
    .map(|prompt| prompt.map_err(|error| error.to_string()));
    let notice = step
        .filter(|_| matches!(step_kind, Some(Kind::Message(_))))
        .map(|step| Notice::text(state, &t.record, paths, step, &mut digests));
    let head_start = if step.is_none() && kind == AttemptKind::Script {
        None
    } else {
        super::head(&t.record.scope.path)
    };
    t.now = Timestamp::now();
    if t.bound()? {
        admission.capacity = None;
        persist(&mut t, &guard)?;
        return Ok(Decision::Again);
    }
    if step.is_some() {
        // A trust wait stays open through the agent launch that rechecks it (`agent::launch`).
        if t.record
            .wait
            .as_ref()
            .is_none_or(|wait| wait.outcome != "trust")
        {
            t.close_wait();
        }
        seen.clear();
        t.charge_visit();
        t.record.entered_at = t.now;
    }
    let seq = t.record.next_seq;
    t.record.next_seq += 1;
    if let Some(held) = &mut t.record.held {
        held.attempt.woken = false;
    }
    let reserved = started.map(|entries| runs::reserve(entries, head_start.clone()));
    t.record.attempt = Some(LiveAttempt {
        kind,
        // A judge lives until it answers, as a session does.
        lifecycle: match step {
            Some(step) => step.lifecycle(),
            None if kind == AttemptKind::Judge => workflow::StepLifecycle::Session,
            None => workflow::StepLifecycle::Turn,
        },
        seq,
        node: t.record.node.clone(),
        visit: step.map(|_| t.record.visits_to(&t.record.node)),
        started_past_limit: admission
            .capacity
            .as_ref()
            .and_then(|(_, _, answer)| match answer {
                Ok(throttle::Attempt::Turn(turn)) => turn.started_past_limit().map(str::to_owned),
                Ok(throttle::Attempt::Held(hold)) if !waits => Some(hold.text.clone()),
                Err(error)
                    if !waits && !matches!(error, throttle::ThrottleError::Oversized { .. }) =>
                {
                    Some(error.to_string())
                }
                _ => None,
            }),
        started_at: t.now,
        host: agent::identity(),
        woken: false,
        asking: None,
        held_since: None,
        held_on: None,
        asked_ms: 0,
        judged: None,
        push: None,
        message: notice.is_some().then(crate::ids::MessageId::new),
        child: None,
        run: None,
        head_start,
        digests,
        ending: None,
        answer: None,
        reminded: false,
        evidence: None,
        runs: reserved,
    });
    persist(&mut t, &guard)?;
    write_context(&t.record, paths, spec)?;
    if kind == AttemptKind::Workflow {
        return Ok(Decision::Runs(Box::new(t.record)));
    }
    if let Some(text) = notice {
        return Ok(
            Notice::of(t.record, spec, text).map_or(Decision::Again, |notice| {
                Decision::Message(Box::new(notice))
            }),
        );
    }
    if let Some(mut prompt) = prompt {
        if let Some(reason) = launch_error {
            prompt = Err(reason);
        }
        let turn = match admission.capacity.take() {
            Some((_, _, Ok(throttle::Attempt::Turn(turn)))) => Some(turn),
            _ => None,
        };
        return Ok(Decision::Launch(Box::new((t.record, prompt, turn, evict))));
    }
    Ok(Decision::Evaluate(Box::new(t.record)))
}

/// The `capacity` failure of the current agent step, which waited from `first`. A start that
/// can never fit records `never_fits`, so the run's outcome reads a configuration refusal
/// rather than a wait that gave up.
fn capacity_failure(
    t: &mut Transition<'_>,
    reason: String,
    first: Timestamp,
    never_fits: bool,
) -> std::result::Result<(), crate::utils::time::TimeInputErr> {
    let node = t.record.node.clone();
    let waited_ms = t.now.duration_since(first).as_millis().max(0);
    let mut detail = json!({"waited_ms":waited_ms, "first":first});
    if never_fits {
        detail["never_fits"] = json!(true);
    }
    t.fail(None, &node, spec::Cause::Capacity, reason, detail)
}

fn prepare_capacity(
    t: &mut Transition<'_>,
    step: &Node,
    groups: Vec<throttle::StartGroup>,
    admission: &mut Admission,
    guard: &Commit<'_>,
    waits: bool,
    host_gated: bool,
) -> Result<Option<Decision>> {
    let machine_gated = host_gated && step.throttle() != Some(crate::config::ThrottleSwitch::Off);
    let limits =
        (t.spec.limit().is_some() || step.limit().is_some()).then(|| throttle::WorkflowStart {
            workflow: t.record.workflow.clone(),
            step: t.record.node.clone(),
            run: t.record.id.clone(),
            arrival: t
                .record
                .wait
                .as_ref()
                .filter(|wait| wait.outcome == "capacity")
                .map_or(t.now, |wait| wait.first),
            workflow_limit: t.spec.limit().map(start_limit),
            step_limit: step.limit().map(start_limit),
        });
    if let Some(wait) = t
        .record
        .wait
        .as_ref()
        .filter(|wait| wait.outcome == "capacity")
        && wait.gives_up_at.is_some_and(|at| t.now >= at)
    {
        let reason = wait
            .detail
            .clone()
            .unwrap_or_else(|| "the capacity wait gave up".into());
        let first = wait.first;
        capacity_failure(t, reason, first, false)?;
        admission.capacity = None;
        persist(t, guard)?;
        return Ok(Some(Decision::Again));
    }
    if let Some((_, _, Err(error @ throttle::ThrottleError::Oversized { .. }))) =
        &admission.capacity
    {
        // A start that can never fit fails before it counts a visit.
        let first = t
            .record
            .wait
            .as_ref()
            .filter(|wait| wait.outcome == "capacity")
            .map_or(t.now, |wait| wait.first);
        capacity_failure(t, error.to_string(), first, true)?;
        admission.capacity = None;
        persist(t, guard)?;
        return Ok(Some(Decision::Again));
    }
    let Some((_, _, answer)) = &admission.capacity else {
        return Ok(Some(Decision::Admit(Box::new((
            t.record.next_seq,
            t.record.node.clone(),
            throttle::Run {
                machine_gated,
                limits,
                task: t.record.task.clone().unwrap_or_default(),
                fire: t.record.loop_fire.clone(),
                root: t.record.project_root.clone(),
                checkout: t.record.scope.path.clone(),
                // A worktree not made yet is measured where it will be made.
                disk: destination(&t.record, step)
                    .ok()
                    .and_then(|dir| {
                        dir.ancestors()
                            .find(|dir| dir.exists())
                            .map(Path::to_path_buf)
                    })
                    .unwrap_or_else(|| t.record.scope.path.clone()),
                workspace: crate::ids::WorkspaceId::from_project_root(&t.record.project_root),
                groups,
                gives_up_ms: t
                    .record
                    .wait
                    .as_ref()
                    .and_then(|wait| wait.gives_up_at)
                    .and_then(|at| u64::try_from(at.as_millisecond()).ok()),
                skip: !waits,
            },
        )))));
    };
    let hold = match answer {
        Ok(throttle::Attempt::Held(hold)) if waits => hold.clone(),
        // Admission could not answer; a standing capacity wait keeps what it last learned.
        Err(error) if waits && queue_lock_timed_out(error) => {
            if t.record
                .wait
                .as_ref()
                .is_some_and(|wait| wait.outcome == "capacity")
            {
                return Ok(Some(Decision::Stop));
            }
            throttle::Hold {
                kind: crate::ids::HoldKind::Queue,
                text: format!("waiting for the start queue: {error}"),
                kinds: Vec::new(),
            }
        }
        _ => return Ok(None),
    };
    t.step_wait("capacity", Some(hold.text));
    let wait = t
        .record
        .wait
        .as_mut()
        .expect("capacity wait was just recorded");
    wait.kinds = hold.kinds;
    wait.hold = Some(hold.kind);
    if wait.kinds.is_empty() {
        wait.kinds = groups.into_iter().map(|group| group.kind).collect();
        wait.kinds.sort();
        wait.kinds.dedup();
    }
    wait.gives_up_at = match step.capacity_wait() {
        Some(crate::config::CapacityWait::Duration(duration)) => {
            wait.first.checked_add(duration).ok()
        }
        Some(crate::config::CapacityWait::Forever) => None,
        None => t.record.give_up,
    };
    // A give-up instant already behind the first hold gives up on this pass.
    let expired = wait.gives_up_at.is_some_and(|at| t.now >= at);
    persist(t, guard)?;
    Ok(Some(if expired {
        Decision::Again
    } else {
        Decision::Stop
    }))
}

/// Contention on the machine's start queue, which a later advance retries as a capacity wait.
fn queue_lock_timed_out(error: &throttle::ThrottleError) -> bool {
    matches!(
        error,
        throttle::ThrottleError::Lock(crate::disk::lock::LockErr::Timeout { .. })
    )
}

/// Whether a lifecycle signal came from the attempt's own leader: its handle, compared
/// without a channel, or the session its supervised run recorded, read through `session` only
/// when the handle does not match and the signal names a session.
fn from_leader(
    leader: &workflow::AttemptRun,
    signal: &Signal,
    session: impl FnOnce(&workflow::AttemptRun) -> Option<crate::ids::AgentSessionId>,
) -> bool {
    if signal.source != crate::store::event::SignalSource::Lifecycle {
        return false;
    }
    let name = |handle: &str| {
        handle
            .split_once('#')
            .map_or(handle, |(name, _)| name)
            .to_owned()
    };
    let field = |key: &str| signal.payload.get(key).and_then(serde_json::Value::as_str);
    if field("handle").is_some_and(|handle| name(handle) == name(&leader.handle)) {
        return true;
    }
    field("session")
        .is_some_and(|recorded| session(leader).is_some_and(|agent| agent.as_str() == recorded))
}

/// The wait an occupied checkout puts an agent step in, with its detail, or `None` when the step
/// may launch: an open turn blocks every step, and any occupant blocks a step without
/// `takeover`. An `occupied` wait keeps the occupants' handles, joined by ", ", as its detail.
fn occupancy_wait(occupancy: &Occupancy, step: &Node) -> Option<(&'static str, Option<String>)> {
    match occupancy {
        Occupancy::Blocked(_) => Some(("takeover", None)),
        Occupancy::Occupied(handles) if step.occupancy() != Some(OccupancyPolicy::Takeover) => {
            Some((
                "occupied",
                (!handles.is_empty()).then(|| handles.join(", ")),
            ))
        }
        Occupancy::Free | Occupancy::Occupied(_) => None,
    }
}

fn start_limit(limit: &super::definition::Limit) -> throttle::StartLimit {
    throttle::StartLimit {
        max_parallel: limit.max_parallel,
        stagger: limit.stagger.as_ref().map(Parsed::result),
    }
}

/// The checkout a step launches into: its named worktree, else the run's scope.
fn destination(record: &RunRecord, step: &Node) -> Result<std::path::PathBuf> {
    let Some(name) = step.worktree() else {
        return Ok(record.scope.path.clone());
    };
    crate::worktree::worktree_path(
        &record.project_root,
        &crate::config::MachineConfig::load_lenient().agents.worktree,
        name,
    )
    .map_err(|error| WorkflowErr::Refused(format!("{error:#}")))
}

fn write_context(record: &RunRecord, paths: &WorkflowPaths, spec: &Definition) -> Result<()> {
    // Context belongs to the published attempt, including a restored session.
    let attempt = record
        .attempt
        .as_ref()
        .expect("context belongs to a recorded attempt");
    let step = spec.step(&record.node).is_some();
    let mut context = json!({"run":record.id, "prompt":record.prompt, "node":record.node, "seq":attempt.seq, "key":record.key, "input":record.input, "signs_path":paths.signs(step.then_some(record.node.as_str())), "prev_attempt":record.prev_attempt});
    let visited = record.visits.iter().filter(|(_, visits)| **visits > 0);
    context["step_visits"] = json!(visited.collect::<BTreeMap<_, _>>());
    context["key_visits"] = json!(record.key_visits);
    if !record.joined.is_empty() {
        context["joined"] = json!(record.joined);
    }
    if step {
        let visits = record.visits_to(&record.node);
        context["visits"] = json!(visits);
        context["visit"] = json!(attempt.visit.unwrap_or(visits));
    }
    if let Some(session) = record
        .held
        .as_ref()
        .map(|held| &held.attempt)
        .or(record.attempt.as_ref())
        .filter(|attempt| {
            attempt.ending.is_none()
                && spec
                    .step(&attempt.node)
                    .is_some_and(|step| !step.rest_check().is_empty())
        })
    {
        let visits = record.visits_to(&session.node);
        context["live_attempt"] = json!({
            "step":session.node, "seq":session.seq,
            "visit":session.visit.unwrap_or(visits),
            "visits":visits,
            "key":record.key, "started_at":session.started_at,
            "handle":session.run.as_ref().map(|run| &run.handle),
            "run_id":session.run.as_ref().map(|run| &run.run_id),
            "claim_path":paths.claim(session.seq), "head_start":session.head_start,
            "turn_end":session.judged
        });
    }
    crate::disk::atomic::write_temp_then_rename(&paths.context, &context)?;
    Ok(())
}

pub fn cancel(
    state: &StatePaths,
    id: &WorkflowRunId,
    host: &dyn AttemptHost,
    reason: Option<&str>,
) -> Result<bool> {
    let paths = state.workflow(id);
    let guard = Commit::acquire(state, Some(host))?;
    let Some(record) = reload(&paths)? else {
        return Ok(false);
    };
    if record.state.is_terminal() {
        return Ok(false);
    }
    // Cancel reads only the record; the definition, when it still parses, classifies only the
    // outcome's `acted`.
    let spec = spec::load(&record.definition_dir(&paths)).unwrap_or_else(|_| Definition::empty());
    let t = Transition {
        record,
        spec: &spec,
        paths: &paths,
        now: Timestamp::now(),
        entries: Vec::new(),
    };
    fit::close(state, &paths, t, guard, host, fit::Closing::Cancel(reason))?;
    Ok(true)
}

/// The runs `record`'s current attempt started that are still running: a cancel stops only the
/// step's waiting, so these go on. A run the step reserved but never started has no home and is
/// left out, as is one whose record cannot be read.
pub fn started_runs_running(
    state: &StatePaths,
    record: &crate::store::workflow::RunRecord,
) -> Vec<WorkflowRunId> {
    record
        .attempt
        .iter()
        .flat_map(|attempt| &attempt.runs)
        .flat_map(|started| &started.runs)
        .filter(|started| started.ended.is_none())
        .filter(|started| {
            matches!(
                crate::store::workflow::find(state, &started.id).ok().flatten().map(|found| found.class),
                Some(crate::store::workflow::RunClass::Current(child)) if !child.state.is_terminal()
            )
        })
        .map(|started| started.id.clone())
        .collect()
}

pub fn restart(
    state: &StatePaths,
    id: &WorkflowRunId,
    resume: Option<(u64, crate::ids::AgentSessionId)>,
    host: &dyn AttemptHost,
) -> Result<(RunRecord, Option<Advance>)> {
    let paths = state.workflow(id);
    let reader = Reader::new();
    let guard = Commit::acquire(state, Some(host))?;
    let record = workflow::load(&paths)?;
    let spec = reader.admitted(&paths, &record)?;
    let mut t = Transition {
        record,
        spec: &spec,
        paths: &paths,
        now: Timestamp::now(),
        entries: Vec::new(),
    };
    if t.record.state.is_terminal() {
        let word = match t.record.state {
            RunState::Done if t.record.once => "tried",
            state => state.as_str(),
        };
        return Err(WorkflowErr::Refused(format!(
            "workflow run {id} is {word}; cannot restart"
        )));
    }
    if t.record
        .session_attempt()
        .and_then(|attempt| attempt.ending.as_ref())
        .is_some_and(|ending| ending.cause == EndCause::Cancel)
    {
        return Err(WorkflowErr::Refused(format!(
            "workflow run {id} is canceling; cannot restart"
        )));
    }
    let step = t
        .record
        .session_attempt()
        .map_or(&t.record.node, |attempt| &attempt.node)
        .clone();
    if !matches!(spec.step_kind(&step), Some(Kind::Agent(_))) {
        let kind = if spec.check(&step).is_some() {
            "a check"
        } else if matches!(spec.step_kind(&step), Some(Kind::Message(_))) {
            "a message step"
        } else {
            "a command step"
        };
        let reason = t
            .record
            .park
            .as_ref()
            .map(|park| format!("; @user: {}", park.label()))
            .or_else(|| {
                t.record
                    .wait
                    .as_ref()
                    .map(|wait| format!("; waiting on {}", wait.outcome))
            })
            .unwrap_or_default();
        return Err(WorkflowErr::Refused(format!(
            "node {step} is {kind}{reason}; restart requires an agent step"
        )));
    }
    if let Some((seq, _)) = &resume
        && t.record
            .session_attempt()
            .map(|attempt| attempt.seq)
            .or_else(|| {
                t.record
                    .prev_attempt
                    .as_ref()
                    .filter(|previous| {
                        t.record.state == RunState::Parked && previous.step == t.record.node
                    })
                    .map(|previous| previous.seq)
            })
            != Some(*seq)
    {
        return Err(WorkflowErr::Refused(
            "the step attempt changed during --continue preflight; retry the restart".into(),
        ));
    }
    if t.record.restart.is_some() {
        return Err(WorkflowErr::Refused(
            "this step is already restarting".into(),
        ));
    }
    let continued = resume.is_some();
    if t.record.held.is_some() {
        rest::interrupt(&mut t, "restart");
    }
    t.record.restart = Some(workflow::Restart {
        resume: resume.map(|(_, session)| session),
        settled: None,
    });
    if continued
        && t.record.attempt.is_none()
        && t.record.state == RunState::Parked
        && let Some(previous) = t.record.prev_attempt.as_ref()
        && previous.step == step
        && let Some(run_id) = &previous.run_id
        && let Some(handle) = &previous.handle
    {
        t.record.restart.as_mut().expect("staged restart").settled = Some(previous.seq);
        t.record.attempt = Some(LiveAttempt {
            kind: AttemptKind::Agent,
            lifecycle: spec.step(&step).expect("restarted step").lifecycle(),
            seq: previous.seq,
            node: step.clone(),
            visit: Some(previous.visit),
            started_past_limit: None,
            started_at: previous.started_at,
            host: agent::identity(),
            run: Some(workflow::AttemptRun {
                run_id: run_id.clone(),
                handle: handle.clone(),
            }),
            head_start: previous.head_start.clone(),
            child: None,
            digests: BTreeMap::new(),
            ending: None,
            answer: None,
            reminded: false,
            evidence: None,
            woken: false,
            asking: None,
            held_since: None,
            held_on: None,
            asked_ms: 0,
            judged: None,
            push: None,
            message: None,
            runs: None,
        });
        t.record.state = RunState::Active;
        t.record.park = None;
    }
    let busy = if let Some(attempt) = &t.record.attempt {
        let busy = (attempt.ending.is_some() || attempt.run.is_none())
            && crate::proc::process_is_live(attempt.host.pid, attempt.host.start.as_deref());
        let observed = match &attempt.run {
            Some(run) => host.observe(run, Observation::Attempt)?,
            None => agent::empty_observation(),
        };
        t.stage_agent_end(
            Ending {
                outcome: AttemptOutcome::Canceled,
                cause: EndCause::Restart { continued },
                route: None,
                reason: None,
            },
            &observed,
        );
        if !busy {
            t.record.attempt.as_mut().expect("staged restart").host = agent::identity();
        }
        busy
    } else {
        t.restart_step(&step, continued);
        false
    };
    persist(&mut t, &guard)?;
    let record = t.record;
    drop(guard);
    if !busy && record.attempt.is_some() {
        agent::finish(state, &paths, &spec, &record, host, None)?;
    }
    let Some(record) = reload(&paths)? else {
        return Ok((record, None));
    };
    let advance = if record.state == RunState::Active {
        Some(spawn(&record)?)
    } else {
        None
    };
    Ok((record, advance))
}

pub fn resume(
    state: &StatePaths,
    id: &WorkflowRunId,
    host: &dyn AttemptHost,
    at: Option<&str>,
) -> Result<RunRecord> {
    let paths = state.workflow(id);
    let reader = Reader::new();
    let record = {
        let guard = Commit::acquire(state, Some(host))?;
        let record = workflow::load(&paths)?;
        let spec = reader.admitted(&paths, &record)?;
        if record.state.is_terminal() {
            return Err(WorkflowErr::Refused(
                "terminal workflow runs cannot resume".into(),
            ));
        }
        // A try always shows as its id: its address never selects it.
        if at.is_some() && record.once {
            return Err(WorkflowErr::Refused(format!(
                "workflow run {id} is a try, which ends at its node and cannot be moved; cancel \
                 it with `rimz {}`",
                workflow::workflow_command("cancel", id.as_str(), &[])
            )));
        }
        if let Some(node) = at
            && spec.node(node).is_none()
        {
            return Err(WorkflowErr::Refused(format!(
                "unknown workflow node {node}"
            )));
        }
        if let Some(target) = at
            && let Some(max) = spec
                .node(target)
                .and_then(|node| node.visit_cap(record.visit_grant(target)))
            && record.visits_to(target) >= max
        {
            return Err(WorkflowErr::SpentVisits {
                step: target.into(),
                used: record.visits_to(target),
                max,
            });
        }
        if record.state == RunState::Active && at.is_none() {
            return Err(WorkflowErr::Refused(
                "an active run needs --at <node> to resume; `rimz workflow extend` changes its \
                 bounds"
                    .into(),
            ));
        }
        if at.is_some()
            && record.attempt.as_ref().is_some_and(|attempt| {
                attempt.kind.owns_agent()
                    && (attempt.ending.is_some() || attempt.run.is_none())
                    && crate::proc::process_is_live(attempt.host.pid, attempt.host.start.as_deref())
            })
        {
            return Err(WorkflowErr::Refused(format!(
                "the attempt at {} is settling; retry resume after it finishes",
                record.node
            )));
        }
        let mut t = Transition {
            record,
            spec: &spec,
            paths: &paths,
            now: Timestamp::now(),
            entries: Vec::new(),
        };
        // A pending restart's session resumes at the step it was taken for, and nowhere else.
        if let Some(target) = at
            && t.record
                .session_attempt()
                .map_or(&t.record.node, |attempt| &attempt.node)
                != target
        {
            t.record.restart = None;
        }
        if let Some(target) = at
            && t.record.state == RunState::Active
        {
            if t.record.held.is_some() {
                rest::interrupt(&mut t, "resume");
            }
            t.close_wait();
            let orphan = orphaned_notice(&t.record);
            if move_live_attempt(&mut t, target)? {
                persist(&mut t, &guard)?;
                let record = t.record;
                drop(guard);
                if let Some(message) = orphan {
                    host.retire(&message)?;
                }
                spawn(&record)?;
                return Ok(record);
            }
            t.enter(target.into());
        }
        if t.record.state == RunState::Parked {
            t.close_wait();
            t.enter(at.map_or_else(|| t.record.node.clone(), Into::into));
            t.record.park = None;
            t.record.state = RunState::Active;
        }
        t.push(None, JournalEvent::Resume);
        persist(&mut t, &guard)?;
        t.record
    };
    spawn(&record)?;
    Ok(record)
}

/// What `extend` granted: the run as written, and the step its visits went to.
#[derive(Debug)]
pub struct Extension {
    pub record: RunRecord,
    pub step: Option<String>,
}

/// Record a grant on a live run and nothing else: `visits` adds visits to one step's
/// `max-visits`, the step named or else the one the run's session is at, and `deadline` sets
/// the run's deadline, re-arming a fired one. An active run advances to see it.
pub fn extend(
    state: &StatePaths,
    id: &WorkflowRunId,
    host: &dyn AttemptHost,
    visits: Option<(Option<&str>, u64)>,
    deadline: Option<spec::When>,
) -> Result<Extension> {
    let paths = state.workflow(id);
    let reader = Reader::new();
    let guard = Commit::acquire(state, Some(host))?;
    let record = workflow::load(&paths)?;
    let spec = reader.admitted(&paths, &record)?;
    if record.state.is_terminal() {
        return Err(WorkflowErr::Refused(
            "terminal workflow runs cannot be extended".into(),
        ));
    }
    let granted = visits
        .map(|(step, count)| granted_step(&spec, &record, step).map(|step| (step, count)))
        .transpose()?;
    let mut t = Transition {
        record,
        spec: &spec,
        paths: &paths,
        now: Timestamp::now(),
        entries: Vec::new(),
    };
    if let Some((step, count)) = &granted {
        let grant = t.record.visit_grants.entry(step.clone()).or_default();
        *grant = grant
            .checked_add(*count)
            .ok_or_else(|| WorkflowErr::Refused("visit grant overflow".into()))?;
    }
    if let Some(when) = deadline {
        let zone = crate::config::MachineConfig::load_time_zone_lenient();
        let at = when
            .resolve(t.now, &zone)
            .map_err(|e| WorkflowErr::Refused(format!("invalid deadline: {e}")))?;
        t.record.deadline = Some(at);
        t.record.deadline_fired = false;
    }
    let (step, visits) = granted.map_or((None, None), |(step, count)| (Some(step), Some(count)));
    t.push(
        None,
        JournalEvent::Extend {
            step: step.clone(),
            visits,
            deadline: deadline.and(t.record.deadline),
        },
    );
    persist(&mut t, &guard)?;
    let record = t.record;
    drop(guard);
    if record.state == RunState::Active {
        spawn(&record)?;
    }
    Ok(Extension { record, step })
}

/// The step a visit grant raises: `named`, else the one a staged `resume --at` moves the run
/// to, else the one the run's session is at, else its node; refused where that is no step with
/// a `max-visits` to raise.
fn granted_step(spec: &Definition, record: &RunRecord, named: Option<&str>) -> Result<String> {
    let step = named.or(record.moving_to()).unwrap_or_else(|| {
        record
            .session_attempt()
            .map_or(&record.node, |attempt| &attempt.node)
    });
    let refusal = match (spec.node(step), spec.step(step)) {
        (None, _) => format!("{step} is not a step of workflow {}", record.workflow),
        (Some(_), None) if named.is_some() => {
            format!("{step} is a check, which has no visits to grant; name a step")
        }
        (Some(_), None) => format!(
            "the run is at the check {step}, which has no visits to grant; name a step: \
             `rimz workflow extend <run> <step> --visits +N`"
        ),
        (_, Some(node)) if node.visit_cap(0).is_none() => {
            format!("{step} sets no max-visits, so a visit grant changes nothing")
        }
        (_, Some(_)) => return Ok(step.to_owned()),
    };
    Err(WorkflowErr::Refused(refusal))
}

/// End the live attempt `resume --at` moves the run away from, its route going to `target`:
/// an agent or judge attempt is staged canceled for the next advance to stop, a step's child is
/// killed and its attempt settled, and a check's evaluation is abandoned. Whether the
/// settlement already moved the run.
fn move_live_attempt(
    t: &mut Transition<'_>,
    target: &str,
) -> std::result::Result<bool, crate::utils::time::TimeInputErr> {
    let Some(attempt) = &mut t.record.attempt else {
        return Ok(false);
    };
    let ending = Ending {
        outcome: AttemptOutcome::Canceled,
        cause: EndCause::Resume,
        route: Some(workflow::Verdict {
            node: attempt.node.clone(),
            entered_at: t.record.entered_at,
            at: t.now,
            target: target.into(),
            object: t.record.input.clone().unwrap_or_else(|| json!({})),
            reason: ParkReason::User,
        }),
        reason: None,
    };
    if attempt.kind.owns_agent() {
        attempt.ending = Some(ending);
        if attempt.run.is_some() {
            // No off-lock owner is launching this published session.
            attempt.host = workflow::Host {
                pid: 0,
                start: None,
            };
        }
        return Ok(true);
    }
    let reason = Some(format!("resumed at {target}"));
    t.finish_script(ending, None, None, reason)
}

/// The task's live runs that have not entered an agent, message or runs step: the runs a removal
/// or redefinition of the task cancels, since nothing they started outlives them.
pub(crate) fn unacted_task_runs(
    state: &StatePaths,
    task: &crate::ids::TaskId,
) -> Result<Vec<WorkflowRunId>> {
    if !state.root.exists() {
        return Ok(Vec::new());
    }
    Ok(workflow::live_runs(state)?
        .into_iter()
        .filter(|record| record.started_by(task) && !acted(&state.workflow(&record.id), record))
        .map(|record| record.id)
        .collect())
}

/// Release a removed task's live runs: each stops reporting to loop and names no task. A
/// finished run still owed its collection keeps it, and reports under the task's id.
pub(crate) fn reassign_task(
    state: &StatePaths,
    task: &crate::ids::TaskId,
) -> Result<Vec<WorkflowRunId>> {
    if !state.root.exists() {
        return Ok(Vec::new());
    }
    let guard = Commit::acquire(state, None)?;
    let mut reassigned = Vec::new();
    for mut record in workflow::live_runs(state)? {
        if !record.started_by(task) {
            continue;
        }
        record.task = None;
        record.report = workflow::ReportMark::None;
        workflow::write(&state.workflow(&record.id), &record, &guard)?;
        reassigned.push(record.id);
    }
    Ok(reassigned)
}

/// Fill a checkout's path, board and cohort defaults into one subscription before it is matched.
///
/// `team.stage` defaults to the checkout's board; another team signal, which carries no board,
/// defaults to the cohort of its team that launches in the checkout.
fn delivers(
    project_root: &Path,
    checkout: &Path,
    (selector, mut matches): (
        crate::harness::signal::SignalSelector,
        BTreeMap<String, String>,
    ),
    signal: &Signal,
) -> bool {
    match default_signal_match_key(&selector, &matches) {
        Some("path") => {
            matches.insert("path".into(), checkout.to_string_lossy().into_owned());
        }
        Some("instance") if signal.name.as_str() != "team.stage" => {
            if let Some(team) = signal
                .payload
                .get("team")
                .and_then(serde_json::Value::as_str)
            {
                let own = crate::worktree::own_lane(project_root, checkout);
                // An in-place team at trunk is the named lane of the team.
                let lane = if own.is_trunk() {
                    Some(crate::harness::lanes::team_lane(team))
                } else {
                    Path::new(own.path())
                        .file_name()
                        .map(|_| own.routing_name())
                };
                let Ok(instance) = crate::ids::TeamInstanceId::new(team, lane) else {
                    return false;
                };
                matches.insert("instance".into(), instance.to_string());
            }
        }
        Some("instance") if !matches.contains_key("board") => {
            matches.insert(
                "board".into(),
                crate::harness::scratch::durable_board_path(checkout)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        _ => {}
    }
    resolve_subscription(&selector, &matches, signal) == SignalResolution::Deliver
}

/// A subscribed signal bound for a live session's leader.
struct Forward {
    step: String,
    /// The delivering binding's `prompt`, sent after the signal.
    prompt: Option<String>,
    seq: u64,
    run: workflow::AttemptRun,
    message: crate::ids::MessageId,
}

impl Forward {
    /// The journal row the forward is recorded by, keyed to the session's step and seq.
    fn entry(&self, signal: &Signal) -> workflow::JournalEntry {
        workflow::JournalEntry {
            seq: Some(self.seq),
            at: Timestamp::now(),
            node: self.step.clone(),
            event: JournalEvent::Signal {
                signal: signal.name.as_str().into(),
                message: self.message.clone(),
            },
        }
    }

    /// Queue the journaled forward off-lock; a failure leaves the journal row and warns.
    fn send(
        &self,
        host: &dyn AttemptHost,
        runs: &workflow::RunNames,
        record: &RunRecord,
        signal: &Signal,
    ) {
        let text = forward_text(runs, record, &self.step, self.prompt.as_deref(), signal);
        if let Err(error) = host.forward(&self.run, &self.message, &text) {
            tracing::warn!(
                run = %record.id, step = %self.step, %error,
                "could not forward a subscribed signal to the step leader"
            );
        }
    }
}

/// The forwards a live session's leader gets, one per distinct delivering binding.
///
/// Defaults resolve against the checkout the leader launched in; bindings with the same
/// selector and filter coalesce into the first. The leader never hears its own lifecycle.
fn subscribers(
    spec: &Definition,
    record: &RunRecord,
    signal: &Signal,
    host: &dyn AttemptHost,
) -> Result<Vec<Forward>> {
    let Some(attempt) = record.session_attempt() else {
        return Ok(Vec::new());
    };
    let (Some(node), Some(run)) = (spec.step(&attempt.node), &attempt.run) else {
        return Ok(Vec::new());
    };
    if attempt.lifecycle.is_turn()
        || attempt.ending.is_some()
        || from_leader(run, signal, |run| host.leader_session(run))
    {
        return Ok(Vec::new());
    }
    let checkout = destination(record, node)?;
    let mut seen = Vec::new();
    let mut forwards = Vec::new();
    for wake in node.wakes() {
        let subscription = wake.subscription().value().map_err(SpecErr::clone)?.clone();
        if seen.contains(&subscription) {
            continue;
        }
        seen.push(subscription.clone());
        if !delivers(&record.project_root, &checkout, subscription, signal) {
            continue;
        }
        forwards.push(Forward {
            step: attempt.node.clone(),
            prompt: wake.prompt().map(str::to_owned),
            seq: attempt.seq,
            run: run.clone(),
            message: crate::ids::MessageId::new(),
        });
    }
    Ok(forwards)
}

/// The SIGNAL notice a subscribed step's leader receives.
fn forward_text(
    runs: &workflow::RunNames,
    record: &RunRecord,
    step: &str,
    prompt: Option<&str>,
    signal: &Signal,
) -> String {
    let subject = crate::harness::signal::signal_subject(&signal.name, &signal.payload, runs);
    let mut lines = vec![if subject.is_empty() {
        signal.name.to_string()
    } else {
        format!("{} {subject}", signal.name)
    }];
    lines.extend(crate::harness::signal::signal_details(signal));
    let id = runs.shown(&record.id);
    lines.push(format!(
        "Workflow `{}` step `{step}` subscribes to this signal (run {id}; `rimz {}`).",
        record.workflow,
        workflow::workflow_command("show", &id, &[]),
    ));
    if let Some(prompt) = prompt {
        lines.extend([String::new(), prompt.to_owned()]);
    }
    lines.join("\n")
}

/// Whether a `workflow.*` signal names `record`'s own run, which it never wakes.
fn names_run(signal: &Signal, record: &RunRecord) -> bool {
    signal.name.family() == "workflow"
        && signal
            .payload
            .get("run")
            .and_then(serde_json::Value::as_str)
            == Some(record.id.as_str())
}

/// Whether the current check of an active run subscribes to `signal` and its match delivers it.
fn checks_hear(spec: &Definition, record: &RunRecord, signal: &Signal) -> Result<bool> {
    let Some(check) = spec.check(&record.node) else {
        return Ok(false);
    };
    Ok(check.subscriptions()?.into_iter().any(|subscription| {
        delivers(
            &record.project_root,
            &record.scope.path,
            subscription,
            signal,
        )
    }))
}

/// Whether a lifecycle signal reaches a live run: its current check subscribes and the match
/// delivers it, or a live session subscribes to its family. A run's own `workflow.*` signal
/// reaches no step of that run. Reads records and definitions, and the leader's recorded session
/// through `session` as `from_leader` needs it; it runs where a signal fires, with no attempt
/// host.
#[cfg(test)]
pub(crate) fn hears_lifecycle(
    state: &StatePaths,
    signal: &Signal,
    session: &dyn Fn(&workflow::AttemptRun) -> Option<crate::ids::AgentSessionId>,
) -> Result<bool> {
    for record in workflow::live_runs(state)? {
        if record.state != RunState::Active || names_run(signal, &record) {
            continue;
        }
        let session = record.session_attempt().filter(|attempt| {
            !attempt.lifecycle.is_turn()
                && attempt.ending.is_none()
                && !attempt
                    .run
                    .as_ref()
                    .is_some_and(|run| from_leader(run, signal, session))
        });
        // A check subscribes to no lifecycle family but `workflow`, so every other lifecycle
        // signal reads a definition only for a run with a live session.
        if session.is_none() && signal.name.family() != "workflow" {
            continue;
        }
        // A definition that no longer reads hears nothing; the other runs still do.
        let Ok(spec) = spec::load(&record.definition_dir(&state.workflow(&record.id))) else {
            continue;
        };
        if checks_hear(&spec, &record, signal).unwrap_or(false) {
            return Ok(true);
        }
        let Some(attempt) = session else {
            continue;
        };
        let Some(Ok(subscriptions)) = spec.step(&attempt.node).map(Node::subscriptions) else {
            continue;
        };
        if subscriptions
            .iter()
            .any(|(selector, _)| selector.family() == signal.name.family())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn wake(state: &StatePaths, signal: &Signal, host: &dyn AttemptHost) -> Result<()> {
    let reader = std::cell::OnceCell::new();
    let runs = workflow::RunNames::new(state);
    for record in workflow::live_runs(state)? {
        let paths = state.workflow(&record.id);
        let result: Result<()> = (|| {
            let guard = Commit::acquire(state, Some(host))?;
            let current = workflow::load(&paths)?;
            if current.state != RunState::Active || names_run(signal, &current) {
                return Ok(());
            }
            let spec = spec::load(&current.definition_dir(&paths))?;
            let woken = checks_hear(&spec, &current, signal)?;
            let forwards = subscribers(&spec, &current, signal, host)?;
            if !woken && forwards.is_empty() {
                return Ok(());
            }
            // A run the signal reaches is admitted as an advance would before anything moves.
            let spec = reader
                .get_or_init(Reader::new)
                .admit(&paths, &current, spec)?;
            let entries = forwards.iter().map(|forward| forward.entry(signal));
            if !woken {
                for entry in entries {
                    workflow::append(&paths, &entry, &guard)?;
                }
                drop(guard);
                for forward in &forwards {
                    forward.send(host, &runs, &current, signal);
                }
                return Ok(());
            }
            let mut t = Transition {
                record: current,
                spec: &spec,
                paths: &paths,
                now: Timestamp::now(),
                entries: Vec::new(),
            };
            t.record.recheck_at = None;
            if let Some(attempt) = &mut t.record.attempt {
                attempt.woken = true;
            }
            if let Some(held) = &mut t.record.held {
                held.attempt.woken = true;
            }
            if let Some(wait) = &mut t.record.wait {
                wait.recheck_at = None;
            }
            t.push(
                None,
                JournalEvent::Wake {
                    signal: signal.name.as_str().into(),
                },
            );
            t.entries.extend(entries);
            persist(&mut t, &guard)?;
            drop(guard);
            for forward in &forwards {
                forward.send(host, &runs, &t.record, signal);
            }
            spawn(&t.record).map(drop)
        })();
        if let Err(error) = result {
            tracing::warn!(path = %paths.home.display(), %error, "could not wake workflow; continuing with other runs");
        }
    }
    Ok(())
}

/// Accept the answer of the judge attempt `seq` of run `id`, from its own agent: the run must
/// be active with that attempt current and neither answered nor ended, its timeout not yet
/// passed, and the answer must fit the admitted definition at the judge's check. `recheck_at` resolves now, in the configured
/// time zone, over the object's own. The run is woken to settle the answer.
pub fn submit(
    state: &StatePaths,
    id: &WorkflowRunId,
    seq: u64,
    mut answer: serde_json::Map<String, serde_json::Value>,
    recheck_at: Option<spec::When>,
) -> Result<()> {
    let paths = state.workflow(id);
    let reader = Reader::new();
    let record = {
        let guard = Commit::acquire(state, None)?;
        let refuse = |why: &str| Err(WorkflowErr::Refused(format!("workflow run {id} {why}")));
        let Some(record) = reload(&paths)? else {
            return refuse("is no longer available");
        };
        if record.state != RunState::Active {
            return refuse("is not active");
        }
        let Some(attempt) = record
            .attempt
            .as_ref()
            .filter(|attempt| attempt.kind == AttemptKind::Judge && attempt.seq == seq)
        else {
            return refuse("is no longer waiting on this judge");
        };
        if attempt.answer.is_some() || attempt.ending.is_some() {
            return refuse("already has this judge's answer");
        }
        let spec = reader.admitted(&paths, &record)?;
        let Some(check) = spec
            .check(&record.node)
            .filter(|check| matches!(check.kind(), Some(Kind::Judge(_))))
        else {
            return refuse(&format!("no longer has the judge check {}", record.node));
        };
        // The engine reads an answer before the timeout, so a late one is refused here.
        if super::timeout_at(&spec, &record)?.is_some_and(|at| at <= Timestamp::now()) {
            return refuse(&format!(
                "has passed the timeout of the judge check {}",
                record.node
            ));
        }
        if let Some(when) = recheck_at {
            let zone = crate::config::MachineConfig::load_time_zone_lenient();
            let at = when
                .resolve(Timestamp::now(), &zone)
                .map_err(WorkflowErr::Refused)?;
            answer.insert("recheck_at".into(), json!(at.to_string()));
        }
        let object = super::state::normalize_object(
            serde_json::Value::Object(answer),
            check,
            record.key.as_ref(),
            &spec.edges(&record.node),
        )
        .map_err(|why| {
            let answers = super::brief::answers(&spec, &record);
            WorkflowErr::Refused(format!("{why}; OUTCOME is one of {answers}"))
        })?;
        let mut t = Transition {
            record,
            spec: &spec,
            paths: &paths,
            now: Timestamp::now(),
            entries: Vec::new(),
        };
        t.record
            .attempt
            .as_mut()
            .expect("current judge attempt")
            .answer = Some(object);
        persist(&mut t, &guard)?;
        t.record
    };
    spawn(&record).map(drop)
}

pub fn wake_run(project_root: &Path, id: &WorkflowRunId) -> Result<()> {
    let state = StatePaths::for_project_root(project_root)
        .map_err(|error| WorkflowErr::Refused(error.to_string()))?;
    match reload(&state.workflow(id))? {
        Some(record) => spawn(&record).map(drop),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
