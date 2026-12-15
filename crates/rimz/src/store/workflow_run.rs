//! The record of a run of a workflow script and the files beside it, at
//! `owned/workflow-runs/<id>/`: `record.json`, the only truth; `answers.<generation>.jsonl`, the
//! answer log; `calls.<generation>.jsonl`, the display call log of closed `workflow` calls;
//! `journal.jsonl`, evidence nothing routes on; `files/<generation>/`, the sealed copies of the
//! scripts the run reads; `steps/<number>/`, a command step's directory; and `results/`, the
//! results and inputs too large for a line.
//!
//! The record holds the length of the log and of the journal, so a line past it does not count:
//! [`commit`] is the one writer of all three, under the workspace lock, and cuts a file back to the
//! length the record holds before it appends. The module owns its wire types and imports nothing
//! from `harness`: a block is stored by its name, and a call's object, a result, and a failure as
//! the JSON the harness types serialize to. Transitions belong to the harness.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::disk::lock::WorkspaceLock;
use crate::disk::parse_cache::FileStamp;
use crate::disk::paths::WorkflowRunPaths;
use crate::ids::WorkflowRunId;

/// The record's own shape version; [`load`] refuses a record of any other before decoding it.
pub const VERSION: u32 = 1;

/// A result whose JSON is longer than this is a file under the home, and its line names it.
pub const LINE_RESULT_CAP: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum WorkflowRunStoreErr {
    #[error(transparent)]
    Atomic(#[from] crate::disk::atomic::AtomicErr),
    #[error(transparent)]
    Path(#[from] crate::disk::paths::PathErr),
    #[error("workflow run I/O at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("workflow run JSON at {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(
        "workflow run at {path} has record version {version}, written by another RimZ version; \
         this RimZ reads only version {current}",
        current = VERSION
    )]
    Version { path: PathBuf, version: u64 },
    #[error("{path} holds {found} bytes, fewer than the {recorded} its run's record covers")]
    Short {
        path: PathBuf,
        recorded: u64,
        found: u64,
    },
    #[error("{link} links outside the workflow's directory, so the run does not copy it")]
    Link { link: PathBuf },
}

pub type Result<T> = std::result::Result<T, WorkflowRunStoreErr>;

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> WorkflowRunStoreErr + '_ {
    move |source| WorkflowRunStoreErr::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn json_err(path: &Path) -> impl FnOnce(serde_json::Error) -> WorkflowRunStoreErr + '_ {
    move |source| WorkflowRunStoreErr::Json {
        path: path.to_path_buf(),
        source,
    }
}

/// What a run runs: an installed workflow's name, a directory or file, or a script's text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Name(String),
    Path(PathBuf),
    Script(String),
}

impl Origin {
    /// The origin as a reader names the run: the installed name, the path, or `(script)`.
    pub fn label(&self) -> String {
        match self {
            Self::Name(name) => name.clone(),
            Self::Path(path) => path.display().to_string(),
            Self::Script(_) => "(script)".to_owned(),
        }
    }
}

/// What every launch of a run's step carries, in its supervised run's record, so the run finds it
/// again by it alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub run: WorkflowRunId,
    pub step: u64,
    pub attempt: u32,
}

/// Who started a run, which decides its standing and, for a top-level run, who its ending is
/// reported to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Starter {
    /// A person, from a shell.
    #[default]
    Hand,
    /// An agent, by its launch id; `detach` when it asked for no report.
    Agent {
        kind: crate::ids::AgentKind,
        launch: crate::ids::AgentSessionId,
        #[serde(default)]
        detach: bool,
    },
    /// A loop task's fire: the task's name at the fire, the fire, the evidence line of the
    /// trigger it served, what the fire sealed into the run for its report row, whether it was
    /// fired by hand, the fire's booking chain, and the row's `on`, which the run's launches
    /// carry beside the chain.
    Task {
        task: String,
        fire: crate::ids::FireId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        evidence: Option<String>,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        facts: Value,
        #[serde(default)]
        manual: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        booked_by: Vec<crate::agents::LaunchedBy>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on: Option<crate::config::CheckOn>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        booked_tier: Option<crate::agents::WorkflowTier>,
    },
}

impl Starter {
    /// Whether the run's ending is owed to its starter: an agent that did not detach, or a task.
    pub fn owed(&self) -> bool {
        match self {
            Self::Hand => false,
            Self::Agent { detach, .. } => !detach,
            Self::Task { .. } => true,
        }
    }

    /// Whether `agent` is the agent that started the run, by its launch, as a team's launcher
    /// is matched.
    pub fn is_agent(&self, agent: &crate::agents::AgentState) -> bool {
        matches!(self, Self::Agent { kind, launch, .. }
            if agent.launch_id.as_ref() == Some(launch)
                || (agent.kind == *kind && agent.answers_to(launch)))
    }

    /// The loop fire that started the run.
    pub fn fire(&self) -> Option<&crate::ids::FireId> {
        match self {
            Self::Task { fire, .. } => Some(fire),
            Self::Hand | Self::Agent { .. } => None,
        }
    }

    pub fn allows_repo(&self) -> bool {
        match self {
            Self::Task { booked_tier, .. } => {
                booked_tier.is_none_or(crate::agents::WorkflowTier::allows_repo)
            }
            Self::Hand | Self::Agent { .. } => true,
        }
    }
}

/// How many times a step is started in one files generation before its work gone with no ending
/// fails it `died`.
pub const STARTS: u32 = 3;

/// The attempt a step opens at under files generation `files`. Each generation's steps open past
/// the last attempt the generation before could start, so a pin names one attempt for the run's
/// life and a resume never reads a launch of an earlier copy as its own.
pub const fn first_attempt(files: u32) -> u32 {
    files.saturating_sub(1).saturating_mul(STARTS)
}

impl Record {
    /// Starts made on `step` in this run's current files generation, or `None` for a block that
    /// never starts work (`watch`, `sleep`, `workflow`, `schedule`, `now`).
    pub fn step_attempts(&self, step: &OpenStep) -> Option<u32> {
        matches!(step.block.as_str(), "agent" | "team" | "shell")
            .then(|| step.attempt.saturating_sub(first_attempt(self.files)))
    }

    /// The run's state word: `running` until it ends, then `done`, `failed`, or `canceled`.
    pub fn state(&self) -> &'static str {
        match self.ended.as_ref().map(|ended| &ended.ending) {
            None => "running",
            Some(Ending::Done { .. }) => "done",
            Some(Ending::Failed { .. }) => "failed",
            Some(Ending::Canceled) => "canceled",
        }
    }

    /// The `give_up` of the nearest called workflow enclosing `step`, if one set it.
    pub fn give_up(&self, step: &OpenStep) -> Option<Timestamp> {
        let mut parent = step.parent;
        while let Some(number) = parent {
            let enclosing = self.open.get(&number)?;
            if let Work::Workflow {
                give_up: Some(at), ..
            } = enclosing.work
            {
                return Some(at);
            }
            parent = enclosing.parent;
        }
        None
    }

    /// Whether the tick wakes this run: while it has not ended, since any wake it waits on may
    /// be lost, and after while it owes a report or a stop.
    pub fn needs_tick(&self) -> bool {
        self.ended.is_none() || self.report || !self.owed.is_empty()
    }

    /// The directory `step`'s body works in: the run's checkout joined with the `cwd` of each
    /// enclosing `workflow` call, outermost first. The root's base is the checkout.
    pub fn base(&self, step: &OpenStep) -> PathBuf {
        let mut cwds = Vec::new();
        let mut parent = step.parent;
        let mut depth = 0;
        while let Some(number) = parent {
            if depth >= self.open.len() {
                break;
            }
            let Some(enclosing) = self.open.get(&number) else {
                break;
            };
            if let Some(cwd) = enclosing.object.get("cwd").and_then(Value::as_str) {
                cwds.push(cwd);
            }
            parent = enclosing.parent;
            depth += 1;
        }
        let mut dir = self.checkout.clone();
        for cwd in cwds.into_iter().rev() {
            dir = dir.join(cwd);
        }
        dir
    }

    /// The directory each open step holds: its [`base`](Self::base), and for an open `workflow`
    /// call the base of the steps under it, which a called body with no open step would not show.
    pub fn open_bases(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.open.values().map(|step| match step.work {
            Work::Workflow { .. } => self.place(step),
            _ => self.base(step),
        })
    }

    /// Where step `step` reads and runs: its `cwd`, absolute or relative to its body's
    /// [`base`](Self::base), else its base.
    pub fn place(&self, step: &OpenStep) -> PathBuf {
        let base = self.base(step);
        match step.object.get("cwd").and_then(Value::as_str) {
            Some(cwd) => base.join(cwd),
            None => base,
        }
    }

    /// Whether the run still holds the step attempt `pin` names: the run is open, and the step
    /// is open at that attempt, starting or waiting on its launches.
    pub fn holds(&self, pin: &Pin) -> bool {
        self.ended.is_none()
            && pin.run == self.id
            && self.open.get(&pin.step).is_some_and(|step| {
                step.attempt == pin.attempt
                    && matches!(step.work, Work::Starting { .. } | Work::Launch { .. })
            })
    }

    /// Whether the run is a shell loop task's command: a task's fire starts a top-level script's
    /// text only for its command, and an installed workflow by its name.
    pub fn runs_task_command(&self) -> bool {
        self.parent_run.is_none()
            && matches!(self.starter, Starter::Task { .. })
            && matches!(self.origin, Origin::Script(_))
    }
}

/// The agents of a room's supervised runs, by run id: whom an open step's launches name.
pub struct StepAgents<'a> {
    runs: &'a [crate::store::run::RunRecord],
    agents: &'a [crate::agents::AgentState],
}

impl<'a> StepAgents<'a> {
    pub fn new(
        runs: &'a [crate::store::run::RunRecord],
        agents: &'a [crate::agents::AgentState],
    ) -> Self {
        Self { runs, agents }
    }

    /// The agent of `launch`: a supervised run's, or a team seat's. When swaps leave multiple
    /// rows sharing the launch, returns the current live holder row rather than an ended
    /// predecessor.
    pub fn agent(&self, launch: &str) -> Option<&'a crate::agents::AgentState> {
        if is_seat_launch(launch) {
            return select_launch_holder(
                self.agents
                    .iter()
                    .filter(|agent| !agent.is_provider_subagent() && seat_launch(agent) == launch),
            );
        }
        let id = self
            .runs
            .iter()
            .find(|run| run.run_id.as_str() == launch)?
            .launch_id
            .as_ref()?;
        select_launch_holder(
            self.agents.iter().filter(|agent| {
                !agent.is_provider_subagent() && agent.launch_id.as_ref() == Some(id)
            }),
        )
    }

    /// Whether the agent of `launch` asks or awaits the user: a live row whose native status is
    /// `Waiting`, or that carries an open raised ask (`AgentState::raised_ask`, attached from
    /// `store::raised`). Ended rows never count.
    pub fn asking(&self, launch: &str) -> bool {
        self.agent(launch).is_some_and(|agent| {
            agent.ended_at.is_none()
                && (agent.status == crate::agents::AgentStatus::Waiting
                    || agent.raised_ask.is_some())
        })
    }
}

fn select_launch_holder<'a>(
    mut matched: impl Iterator<Item = &'a crate::agents::AgentState>,
) -> Option<&'a crate::agents::AgentState> {
    let first = matched.next()?;
    let Some(second) = matched.next() else {
        return Some(first);
    };
    let mut rows = Vec::with_capacity(2);
    rows.push(first);
    rows.push(second);
    rows.extend(matched);
    let holders = crate::agents::state::launch_holder(&rows);
    holders
        .iter()
        .copied()
        .find(|agent| !agent.session_over())
        .or_else(|| holders.into_iter().next())
}

const SEAT_LAUNCH_PREFIX: &str = "seat:";

/// A team seat's launch as a team step's launches name it: a seat other than its team's leader
/// carries no supervised run.
pub fn seat_launch(seat: &crate::agents::AgentState) -> String {
    format!("{SEAT_LAUNCH_PREFIX}{}:{}", seat.kind, seat.launch_key())
}

/// Whether `launch` encodes a non-leader team seat (produced by [`seat_launch`]) rather than a
/// supervised run id.
pub fn is_seat_launch(launch: &str) -> bool {
    launch.starts_with(SEAT_LAUNCH_PREFIX)
}

/// The first open agent or team step of `record` that waits on the user: one whose launch
/// `agents` reads as asking or awaiting the user. The one reading of "a step waits on the user"
/// for the sidebar, attention, `rimz workflow list`, and `rimz workflow wait`.
pub fn waits_on_user(record: &Record, agents: &StepAgents<'_>) -> Option<u64> {
    if record.ended.is_some() {
        return None;
    }
    record.open.values().find_map(|step| match &step.work {
        Work::Launch { launches, .. } if launches.iter().any(|launch| agents.asking(launch)) => {
            Some(step.number)
        }
        _ => None,
    })
}

/// A process, by its id and its start token where the platform has one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

/// A timer held while a covered agent or team step waits on the user: when the wait began and a
/// covered step that waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    pub since: Timestamp,
    pub step: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bounds {
    /// How many launches the run may make, restarts included.
    pub launches: u32,
    /// How many calls the script may make.
    pub steps: u64,
    /// How many of the run's agent and team steps may hold a launch at once.
    pub parallel: u32,
    /// The run's timeout duration as given at start or resume (e.g. `"3h"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// When the run fails `timeout`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<Timestamp>,
    /// Held while an open agent or team step waits on the user; absent when counting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<Paused>,
}

/// Where the answer log is: its generation, and the bytes and lines the record covers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogCursor {
    pub generation: u32,
    pub length: u64,
    pub lines: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    pub id: WorkflowRunId,
    pub origin: Origin,
    pub checkout: PathBuf,
    /// The run's `args`, a `null` kept apart from none.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub args: Option<Value>,
    /// The version of the engine that started the run.
    pub engine: u32,
    pub bounds: Bounds,
    /// When the room's holds of a launch give up, for a step no `workflow` call sets its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub give_up: Option<Timestamp>,
    #[serde(default)]
    pub skip_capacity: bool,
    /// Every published start of an agent or team step, restarts included.
    pub launches: u32,
    /// The generation of the sealed copies.
    pub files: u32,
    pub log: LogCursor,
    /// The display call log's length in bytes (`calls.<log.generation>.jsonl`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub display_log: u64,
    /// The journal's length in bytes.
    pub journal: u64,
    /// How many of the log's lines the last script pass covered; none before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered: Option<usize>,
    pub open: BTreeMap<u64, OpenStep>,
    /// Work to stop, kept until a stop succeeds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owed: Vec<Stop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<Ended>,
    pub created_at: Timestamp,
    #[serde(default)]
    pub starter: Starter,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub booked_tier: Option<crate::agents::WorkflowTier>,
    /// The run whose step command started this run, when one did. A nested run carries the
    /// calling run's starter for standing and reports its ending to nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run: Option<WorkflowRunId>,
    /// How many nested workflow starts stand above this run: zero for a top-level hand or task
    /// start, else one past the calling run (for a step command's start) or the run stamped on
    /// the starting agent's launch (or the launch of an agent above it).
    #[serde(default)]
    pub depth: u32,
    /// The ending is owed to the starter, until the report is delivered. Always `false` when
    /// `parent_run` is set.
    #[serde(default)]
    pub report: bool,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

/// A field that is present, `null` included.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

/// A call the log does not answer yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenStep {
    pub number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    pub block: String,
    /// The call's object as the script passed it.
    pub object: Value,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub summary: String,
    pub opened: Timestamp,
    /// How many times the step has been started.
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<Timestamp>,
    /// Held while this step or a step under it waits on the user; absent when counting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<Paused>,
    pub work: Work,
    /// The newest false look recorded for an open `watch` step, updated only when readings change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_look: Option<WatchLook>,
}

/// What an open step waits on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Work {
    /// Nothing started: a first start, or a restart, is due.
    Due,
    /// A start the run's parallel cap or the room holds.
    Held {
        since: Timestamp,
        hold: Hold,
    },
    /// A start in progress by `starter`, which alone may start the work.
    Starting {
        starter: Process,
    },
    /// A command under its host, in `dir`, given `files`.
    Command {
        host: Process,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child: Option<Process>,
        dir: PathBuf,
        files: PathBuf,
    },
    /// A launch, by its launch ids, and an agent's handle.
    Launch {
        launches: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        handle: Option<String>,
    },
    Watch,
    /// A durable sleep until `until`, answered `null` once that instant passes.
    Sleep {
        until: Timestamp,
    },
    /// A called workflow's body, with the `give_up` and `skip_capacity` the call set.
    Workflow {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        give_up: Option<Timestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skip_capacity: Option<bool>,
    },
}

impl Work {
    /// What an open step waits on, in a phrase.
    pub fn waits_on(&self) -> String {
        match self {
            Self::Due => "its start".into(),
            Self::Held {
                hold: Hold::Parallel,
                ..
            } => "the run's parallel cap".into(),
            Self::Held {
                hold: Hold::Room { reason, .. },
                ..
            } => format!("the room: {reason}"),
            Self::Starting { .. } => "a start in progress".into(),
            Self::Command { .. } => "its command".into(),
            Self::Launch {
                handle: Some(handle),
                ..
            } => format!("agent {handle}"),
            Self::Launch { launches, .. } => format!("launch {}", launches.join(", ")),
            Self::Watch => "its watch".into(),
            Self::Sleep { until } => format!(
                "sleep until {}",
                crate::utils::time::format_local_timestamp(*until)
            ),
            Self::Workflow { .. } => "the called workflow".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "snake_case")]
pub enum Hold {
    /// The run's own parallel cap.
    Parallel,
    /// The room, for this reason; with the kind of the machine gate's hold when that gate held
    /// it, or the middleware hold key when launch middleware held it.
    Room {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<crate::ids::HoldKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
}

/// Work a run owes a stop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Stop {
    Launches { launches: Vec<String> },
    Process { process: Process },
    Group { process: Process },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ended {
    pub ending: Ending,
    pub at: Timestamp,
    /// The steps open at the end.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Ending {
    Done {
        result: Value,
    },
    Failed {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<u64>,
        /// The failure that ended the run, when one did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Value>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        launch_refused: bool,
    },
    Canceled,
}

/// Facts about the agent (or team leader) that ran an `agent` or `team` step, recorded when the
/// step settles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
}

/// One seat of a `team` step's cohort, ended seats included, recorded when the step settles.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSeat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub leader: bool,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

/// What the step's agent (or team leader) was doing at the moment of a timeout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutAgentState {
    MidTurn,
    AtRest,
    AskingUser,
    NotRegistered,
    Unknown,
}

/// The agent's state at a timeout, with its identity, turn/rest/ask clock, and open ask text when
/// present.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub state: TimeoutAgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
}

/// Whether a live child taken by a timeout's tree stop was launched as a subagent or an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutChildKind {
    Subagent,
    Agent,
}

/// How RimZ's owed stop acted on a child recorded at a timeout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutChildStop {
    WithParent,
}

/// A live RimZ-launched child that the parent's owed timeout tree stop selects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutChild {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub kind: TimeoutChildKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub provider: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<Timestamp>,
    pub state: TimeoutAgentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub stop: TimeoutChildStop,
}

impl TimeoutAgent {
    /// Classify an agent's turn/waiting state from its projected state row.
    ///
    /// Used both for timeout snapshots (`WorkflowRoom::step_facts`) and live step state
    /// (`cli::workflow_view`) so both paths agree on asking, mid-turn, at-rest (with one
    /// at-rest `since`), and unknown states.
    pub fn from_agent(
        state: &crate::disk::paths::StatePaths,
        holder: Option<&crate::agents::AgentState>,
    ) -> Self {
        let Some(row) = holder.filter(|row| !row.agent_id.is_provisional()) else {
            return Self {
                handle: None,
                provider: None,
                state: TimeoutAgentState::Unknown,
                since: None,
                last_activity: None,
                ask: None,
            };
        };
        let handle = row
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(|name| format!("@{name}"));
        let provider = Some(row.kind.to_string());
        let native_waiting = row.status == crate::agents::AgentStatus::Waiting;
        let raised_ask = row
            .ended_at
            .is_none()
            .then_some(row.raised_ask.as_ref())
            .flatten();
        if native_waiting || raised_ask.is_some() {
            let since = if native_waiting {
                row.open_ask
                    .as_ref()
                    .map(|ask| ask.since)
                    .or(row.waiting_since)
                    .or_else(|| row.actionable_asks().next().map(|(ask, _)| ask.since))
            } else {
                raised_ask.map(|ask| ask.since())
            };
            let ask = open_ask_text(state, row);
            return Self {
                handle,
                provider,
                state: TimeoutAgentState::AskingUser,
                since,
                last_activity: Some(row.last_activity),
                ask,
            };
        }
        let turn_lifecycle_supported = crate::agents::find_definition(row.kind.as_str())
            .is_some_and(|def| def.spec().capabilities.turn_lifecycle.is_ready());
        if !turn_lifecycle_supported {
            return Self {
                handle,
                provider,
                state: TimeoutAgentState::Unknown,
                since: None,
                last_activity: Some(row.last_activity),
                ask: None,
            };
        }
        if row.holds_open_turn() {
            return Self {
                handle,
                provider,
                state: TimeoutAgentState::MidTurn,
                since: row.turn_started_at,
                last_activity: Some(row.last_activity),
                ask: None,
            };
        }
        let rest_marker = row
            .context
            .as_ref()
            .and_then(|ctx| ctx.resting_marker())
            .map(|marker| marker.at);
        let never_started = row.ended_at.is_none()
            && row.turn_started_at.is_none()
            && row.last_prompt_at.is_none()
            && row.turn_ended_at.is_none()
            && row.finished_at.is_none()
            && rest_marker.is_none();
        if matches!(
            row.status,
            crate::agents::AgentStatus::Paused | crate::agents::AgentStatus::Sleeping
        ) || row.phase == crate::agents::TurnPhase::Parked
            || row.budget_park.is_some()
            || never_started
        {
            return Self {
                handle,
                provider,
                state: TimeoutAgentState::Unknown,
                since: None,
                last_activity: Some(row.last_activity),
                ask: None,
            };
        }
        let since = [row.finished_at, row.turn_ended_at, rest_marker]
            .into_iter()
            .flatten()
            .max()
            .or_else(|| row.rest_instant());
        Self {
            handle,
            provider,
            state: TimeoutAgentState::AtRest,
            since,
            last_activity: Some(row.last_activity),
            ask: None,
        }
    }
}

fn open_ask_text(
    state: &crate::disk::paths::StatePaths,
    row: &crate::agents::AgentState,
) -> Option<String> {
    if let Ok(Some(detail)) = crate::agents::read_open_ask(state, row, None) {
        if let Some(question) = detail
            .questions
            .iter()
            .map(|item| item.question.trim())
            .find(|text| !text.is_empty())
        {
            return Some(question.to_owned());
        }
        if let Some(text) = detail
            .open
            .detail
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(text.to_owned());
        }
        if let Some(context) = detail
            .context
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            return Some(context.to_owned());
        }
    }
    row.open_ask
        .as_ref()
        .and_then(|ask| ask.detail.as_deref())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Snapshot of a timed-out agent or team step, read off-lock before the owed stop runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutSnapshot {
    pub agent: TimeoutAgent,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<TimeoutChild>,
}

impl TimeoutSnapshot {
    /// Snapshot for a step that timed out before any supervised run registered for its pin.
    pub fn not_registered() -> Self {
        Self {
            agent: TimeoutAgent {
                handle: None,
                provider: None,
                state: TimeoutAgentState::NotRegistered,
                since: None,
                last_activity: None,
                ask: None,
            },
            children: Vec::new(),
        }
    }
}

/// One false look's time and readings for a `watch` step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchLook {
    pub at: Timestamp,
    pub readings: BTreeMap<String, Option<String>>,
}

/// An open step dropped when its enclosing `workflow` call closed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedStep {
    pub number: u64,
    pub block: String,
    pub summary: String,
}

/// How a call settled.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Settled {
    Result(Value),
    Failure(Value),
}

/// One line of the answer log or display call log.
#[derive(Clone, Debug, PartialEq)]
pub struct AnswerLine {
    pub number: u64,
    pub parent: Option<u64>,
    pub block: String,
    pub digest: String,
    pub phase: Option<String>,
    pub summary: String,
    pub opened: Option<Timestamp>,
    pub at: Timestamp,
    pub input: Option<Value>,
    pub attempts: Option<u32>,
    pub agent: Option<StepAgent>,
    pub seats: Vec<StepSeat>,
    pub board: Option<String>,
    pub at_timeout: Option<TimeoutSnapshot>,
    pub last_look: Option<WatchLook>,
    pub dropped: Vec<DroppedStep>,
    pub launch_refused: bool,
    pub settled: Settled,
}

/// One step of a workflow run as stored: an answered step from the answers log, a closed
/// `workflow` call from the display call log, or an open step from the record.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Answered(AnswerLine),
    Called(AnswerLine),
    Open(OpenStep),
}

impl Step {
    pub fn number(&self) -> u64 {
        match self {
            Self::Answered(line) | Self::Called(line) => line.number,
            Self::Open(step) => step.number,
        }
    }

    pub fn parent(&self) -> Option<u64> {
        match self {
            Self::Answered(line) | Self::Called(line) => line.parent,
            Self::Open(step) => step.parent,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct WireLine {
    number: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<u64>,
    block: String,
    digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
    summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened: Option<Timestamp>,
    at: Timestamp,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<StepAgent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seats: Vec<StepSeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    board: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at_timeout: Option<TimeoutSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_look: Option<WatchLook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dropped: Vec<DroppedStep>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    launch_refused: bool,
    #[serde(flatten)]
    outcome: WireOutcome,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireOutcome {
    Result(Value),
    ResultFile(PathBuf),
    Failure(Value),
}

/// One journal entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub at: Timestamp,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// The script's stage from here, after `after` calls.
    Phase {
        after: u64,
        title: String,
    },
    Log {
        after: u64,
        text: String,
    },
    /// A step's work started, at an attempt.
    Start {
        step: u64,
        attempt: u32,
    },
    Stop {
        stop: Stop,
    },
    End {
        ending: Ending,
    },
}

/// What a sealed copy is: the script's file name, the directory a relative path it names is read
/// against, whether its origin was a directory, the sealed key under the generation directory and
/// relative path inside that sealed root when the copy sits in a sealed repository workflow
/// folder, its resolution tier, or the sentence that refused it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sealed {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_dir: Option<PathBuf>,
    #[serde(default)]
    pub directory: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_rel: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<crate::agents::WorkflowTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

/// What a copy is sealed from.
pub enum SealFrom<'a> {
    Dir(&'a Path),
    File(&'a Path),
    Text(&'a str),
    Refused,
}

/// The sealed outcome under `dir` and the directory of its copy.
pub fn copy_dir(dir: &Path) -> PathBuf {
    dir.join("workflow")
}

#[derive(Default)]
struct WorkflowRunListingCache {
    homes: Vec<(WorkflowRunId, PathBuf)>,
    files: HashMap<WorkflowRunId, CachedHome>,
    listing: Option<Arc<[Record]>>,
    stamps: Option<Arc<[FileStamp]>>,
    directory: Option<(FileStamp, SystemTime)>,
}

#[derive(Clone, Copy)]
struct CachedHome {
    stamp: FileStamp,
    index: Option<usize>,
}

impl CachedHome {
    fn listed(self) -> ListedHome {
        match self.index {
            Some(index) => ListedHome::Cached(index),
            None => ListedHome::Unreadable,
        }
    }
}

enum ListedHome {
    Cached(usize),
    Parsed(Box<Record>),
    Unreadable,
}

thread_local! {
    static WORKFLOW_RUN_LISTINGS: RefCell<HashMap<PathBuf, WorkflowRunListingCache>> =
        RefCell::new(HashMap::new());
}

fn directory_stamp(dir: &Path) -> Result<Option<FileStamp>> {
    match std::fs::metadata(dir) {
        Ok(metadata) => Ok(Some(FileStamp::from_metadata(&metadata))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_err(dir)(source)),
    }
}

fn enumerate_homes(dir: &Path) -> Result<Option<Vec<(WorkflowRunId, PathBuf)>>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_err(dir)(source)),
    };
    let mut homes = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io_err(dir))?;
        if let Some(id) = entry
            .file_name()
            .to_str()
            .and_then(|name| WorkflowRunId::parse(name).ok())
        {
            homes.push((id, entry.path().join("record.json")));
        }
    }
    Ok(Some(homes))
}

fn materialize_cached_homes(
    prefix: &[(WorkflowRunId, PathBuf)],
    files: &HashMap<WorkflowRunId, CachedHome>,
    capacity: usize,
) -> Vec<(WorkflowRunId, FileStamp, ListedHome)> {
    let mut found = Vec::with_capacity(capacity);
    for (id, _) in prefix {
        if let Some(cached) = files.get(id) {
            found.push((id.clone(), cached.stamp, cached.listed()));
        }
    }
    found
}

fn read_home_record(id: &WorkflowRunId, record_path: &Path) -> Option<(FileStamp, ListedHome)> {
    let (read_stamp, bytes) = match crate::disk::parse_cache::read_stamped_bytes(record_path) {
        Ok(read) => read,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(source) => {
            tracing::warn!(
                run = %id,
                error = %io_err(record_path)(source),
                "skipping an unreadable workflow run"
            );
            return None;
        }
    };
    let listed = match decode_record(record_path, &bytes) {
        Ok(record) => ListedHome::Parsed(Box::new(record)),
        Err(error) => {
            tracing::warn!(run = %id, %error, "skipping an unreadable workflow run");
            ListedHome::Unreadable
        }
    };
    Some((read_stamp, listed))
}

pub(crate) type StampedListing = (Arc<[Record]>, Arc<[FileStamp]>);

impl WorkflowRunListingCache {
    fn refresh(&mut self, dir: &Path) -> Result<StampedListing> {
        let scan_started = SystemTime::now();
        let directory = directory_stamp(dir)?;
        if directory.is_none() {
            self.homes.clear();
            self.directory = None;
        } else if !super::run::directory_unchanged(self.directory, directory) {
            #[cfg(test)]
            super::sidecar::testkit::record_enumeration();
            match enumerate_homes(dir)? {
                Some(homes) => {
                    self.homes = homes;
                    self.directory = directory.map(|stamp| (stamp, scan_started));
                }
                None => {
                    self.homes.clear();
                    self.directory = None;
                }
            }
        }
        let mut found: Option<Vec<(WorkflowRunId, FileStamp, ListedHome)>> = None;
        let mut matched_files = 0usize;
        for (pos, (id, record_path)) in self.homes.iter().enumerate() {
            #[cfg(test)]
            super::sidecar::testkit::record_stat();
            let stamp = match std::fs::metadata(record_path) {
                Ok(metadata) => FileStamp::from_metadata(&metadata),
                Err(error) => {
                    if error.kind() != io::ErrorKind::NotFound {
                        tracing::warn!(
                            run = %id,
                            error = %io_err(record_path)(error),
                            "skipping an unreadable workflow run"
                        );
                    }
                    if self.files.contains_key(id) {
                        found.get_or_insert_with(|| {
                            materialize_cached_homes(
                                &self.homes[..pos],
                                &self.files,
                                self.homes.len(),
                            )
                        });
                    }
                    continue;
                }
            };
            if let Some(cached) = self.files.get(id)
                && cached.stamp == stamp
            {
                matched_files += 1;
                if let Some(found) = &mut found {
                    found.push((id.clone(), stamp, cached.listed()));
                }
                continue;
            }
            match read_home_record(id, record_path) {
                Some((read_stamp, listed)) => {
                    found
                        .get_or_insert_with(|| {
                            materialize_cached_homes(
                                &self.homes[..pos],
                                &self.files,
                                self.homes.len(),
                            )
                        })
                        .push((id.clone(), read_stamp, listed));
                }
                None => {
                    if self.files.contains_key(id) {
                        found.get_or_insert_with(|| {
                            materialize_cached_homes(
                                &self.homes[..pos],
                                &self.files,
                                self.homes.len(),
                            )
                        });
                    }
                }
            }
        }
        if found.is_none()
            && matched_files == self.files.len()
            && let (Some(listing), Some(stamps)) = (&self.listing, &self.stamps)
        {
            return Ok((listing.clone(), stamps.clone()));
        }
        let found = found.unwrap_or_else(|| {
            materialize_cached_homes(&self.homes, &self.files, self.homes.len())
        });
        let previous = self.listing.as_deref().unwrap_or_default();
        let mut files = HashMap::with_capacity(found.len());
        let mut rows = Vec::with_capacity(found.len());
        for (id, stamp, listed) in found {
            match listed {
                ListedHome::Cached(index) => rows.push((id, stamp, previous[index].clone())),
                ListedHome::Parsed(record) => rows.push((id, stamp, *record)),
                ListedHome::Unreadable => {
                    files.insert(id, CachedHome { stamp, index: None });
                }
            }
        }
        rows.sort_by_key(|(_, _, record)| std::cmp::Reverse(record.created_at));
        let mut records = Vec::with_capacity(rows.len());
        let mut stamps = Vec::with_capacity(rows.len());
        for (index, (id, stamp, record)) in rows.into_iter().enumerate() {
            files.insert(
                id,
                CachedHome {
                    stamp,
                    index: Some(index),
                },
            );
            records.push(record);
            stamps.push(stamp);
        }
        let listing: Arc<[Record]> = records.into();
        let stamps: Arc<[FileStamp]> = stamps.into();
        self.files = files;
        self.listing = Some(listing.clone());
        self.stamps = Some(stamps.clone());
        Ok((listing, stamps))
    }
}

pub(crate) fn listing(state: &crate::StatePaths) -> Result<Arc<[Record]>> {
    Ok(listing_stamped(state)?.0)
}

pub(crate) fn listing_stamped(state: &crate::StatePaths) -> Result<StampedListing> {
    let dir = state.workflow_runs_dir();
    WORKFLOW_RUN_LISTINGS.with(|caches| {
        let mut caches = caches.borrow_mut();
        if let Some(cache) = caches.get_mut(&dir) {
            return cache.refresh(&dir);
        }
        let mut cache = WorkflowRunListingCache::default();
        let listing = cache.refresh(&dir)?;
        caches.insert(dir, cache);
        Ok(listing)
    })
}

fn decode_record(path: &Path, bytes: &[u8]) -> Result<Record> {
    #[cfg(test)]
    super::sidecar::testkit::record_parse_read();
    #[cfg(any(test, feature = "testkit"))]
    testkit::record_read();
    let value: Value = serde_json::from_slice(bytes).map_err(json_err(path))?;
    let version = value.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version != u64::from(VERSION) {
        return Err(WorkflowRunStoreErr::Version {
            path: path.to_path_buf(),
            version,
        });
    }
    serde_json::from_value(value).map_err(json_err(path))
}

/// The record at `paths`, if the run has one.
pub fn load(paths: &WorkflowRunPaths) -> Result<Option<Record>> {
    load_record(&paths.record)
}

fn load_record(path: &Path) -> Result<Option<Record>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_err(path)(source)),
    };
    decode_record(path, &bytes).map(Some)
}

/// The runs not yet ended in every recorded room under `home`, each with its room. Strict fails on
/// a room whose runs cannot be listed or that holds a run record this RimZ cannot read; best
/// effort skips either.
pub fn unended_under(home: &Path, strict: bool) -> Result<Vec<(crate::StatePaths, Record)>> {
    let rooms = crate::disk::paths::recorded_rooms_under(home)?;
    let mut records = Vec::new();
    for state in rooms {
        if strict {
            for run in list_strict(&state)? {
                if run.ended.is_none() {
                    records.push((state.clone(), run));
                }
            }
            continue;
        }
        match listing(&state) {
            Ok(runs) => records.extend(
                runs.iter()
                    .filter(|run| run.ended.is_none())
                    .cloned()
                    .map(|run| (state.clone(), run)),
            ),
            Err(error) => tracing::debug!(room = %state.root.display(), %error,
                "skipping room whose workflow runs cannot be listed"),
        }
    }
    Ok(records)
}

/// Every run record of the room `state`, the newest first. A record this RimZ cannot read is
/// skipped with a warning, so one broken home hides no other run.
pub fn list(state: &crate::StatePaths) -> Result<Vec<Record>> {
    Ok(listing(state)?.to_vec())
}

fn list_strict(state: &crate::StatePaths) -> Result<Vec<Record>> {
    let dir = state.workflow_runs_dir();
    let Some(homes) = enumerate_homes(&dir)? else {
        return Ok(Vec::new());
    };
    let mut records = Vec::new();
    for (_, record_path) in homes {
        match load_record(&record_path) {
            Ok(Some(record)) => records.push(record),
            Ok(None) => {}
            Err(error) => return Err(error),
        }
    }
    records.sort_by_key(|record| std::cmp::Reverse(record.created_at));
    Ok(records)
}

/// Publish a run's first record by one rename of a staged home `staged`, which holds its first
/// copy; refused when a home of that id exists.
pub fn create(
    staged: &Path,
    paths: &WorkflowRunPaths,
    record: &Record,
    _guard: &WorkspaceLock,
) -> Result<()> {
    crate::disk::atomic::write_temp_then_rename(&staged.join("record.json"), record)?;
    crate::disk::atomic::sync_tree(staged)?;
    Ok(crate::disk::atomic::publish_staged_no_replace(
        staged,
        &paths.home,
    )?)
}

/// The one writer of a run's record, log, and journal. `on_disk` is the record read under
/// `_guard`: the log of `next`'s generation and the journal are cut back to the lengths it holds
/// (refused when shorter), `answers` and `entries` are appended and synced, and `next` replaces
/// the record with the new lengths. A log of a generation other than `on_disk`'s was written
/// whole by [`write_log`], and `next` names its cursor.
pub fn commit(
    paths: &WorkflowRunPaths,
    on_disk: &Record,
    mut next: Record,
    answers: &[AnswerLine],
    calls: &[AnswerLine],
    entries: &[Entry],
    _guard: &WorkspaceLock,
) -> Result<Record> {
    if next.log.generation == on_disk.log.generation {
        let log = paths.answers(next.log.generation);
        let bytes = encode_lines(paths, next.log.generation, answers, false)?;
        next.log.length = append_fitted(&log, on_disk.log.length, &bytes)?;
        next.log.lines = on_disk.log.lines + answers.len();
        let display = paths.calls(next.log.generation);
        let call_bytes = encode_lines(paths, next.log.generation, calls, true)?;
        next.display_log = append_display_fitted(&display, on_disk.display_log, &call_bytes)?;
    }
    let mut journal = Vec::new();
    for entry in entries {
        serde_json::to_writer(&mut journal, entry).map_err(json_err(&paths.journal))?;
        journal.push(b'\n');
    }
    next.journal = append_fitted(&paths.journal, on_disk.journal, &journal)?;
    crate::disk::atomic::write_temp_then_rename(&paths.record, &next)?;
    Ok(next)
}

/// Write a whole new log of `generation` holding `lines` and display `calls`, replacing any file
/// of that generation (one the record does not name yet), its large results and inputs included,
/// and give its cursor and display-log length.
pub fn write_log(
    paths: &WorkflowRunPaths,
    generation: u32,
    lines: &[AnswerLine],
    calls: &[AnswerLine],
    _guard: &WorkspaceLock,
) -> Result<(LogCursor, u64)> {
    let prefix = format!("{generation}.");
    for entry in read_dir(&paths.results())? {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let path = entry.path();
            std::fs::remove_file(&path).map_err(io_err(&path))?;
        }
    }
    let bytes = encode_lines(paths, generation, lines, false)?;
    crate::disk::atomic::write_bytes_atomically(&paths.answers(generation), &bytes)?;
    let display_log = if calls.is_empty() {
        let path = paths.calls(generation);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(io_err(&path)(source)),
        }
        0
    } else {
        let call_bytes = encode_lines(paths, generation, calls, true)?;
        crate::disk::atomic::write_bytes_atomically(&paths.calls(generation), &call_bytes)?;
        call_bytes.len() as u64
    };
    Ok((
        LogCursor {
            generation,
            length: bytes.len() as u64,
            lines: lines.len(),
        },
        display_log,
    ))
}

/// Remove every log, display call log, large sidecar, and files generation `record` does not name.
pub fn remove_stale(
    paths: &WorkflowRunPaths,
    record: &Record,
    _guard: &WorkspaceLock,
) -> Result<()> {
    for entry in read_dir(&paths.home)? {
        let name = entry.file_name();
        let Some(generation) = name
            .to_str()
            .and_then(|name| {
                name.strip_prefix("answers.")
                    .or_else(|| name.strip_prefix("calls."))
            })
            .and_then(|name| name.strip_suffix(".jsonl"))
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if generation != record.log.generation {
            let path = entry.path();
            std::fs::remove_file(&path).map_err(io_err(&path))?;
        }
    }
    let generation = format!("{}.", record.log.generation);
    for entry in read_dir(&paths.results())? {
        if !entry.file_name().to_string_lossy().starts_with(&generation) {
            let path = entry.path();
            std::fs::remove_file(&path).map_err(io_err(&path))?;
        }
    }
    let files = paths.home.join("files");
    for entry in read_dir(&files)? {
        if entry.file_name().to_str() != Some(record.files.to_string().as_str()) {
            let path = entry.path();
            std::fs::remove_dir_all(&path).map_err(io_err(&path))?;
        }
    }
    Ok(())
}

fn read_dir(dir: &Path) -> Result<Vec<std::fs::DirEntry>> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>().map_err(io_err(dir)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(source) => Err(io_err(dir)(source)),
    }
}

/// The log's lines the record covers, in the order they arrived, each with its whole outcome.
pub fn answers(paths: &WorkflowRunPaths, record: &Record) -> Result<Vec<AnswerLine>> {
    let path = paths.answers(record.log.generation);
    let bytes = covered(&path, record.log.length)?;
    decode_lines(&path, &bytes, false)
}

/// The closed `workflow` calls recorded in the display call log (`calls.<generation>.jsonl`)
/// that `record` covers. Missing or short display logs return empty, and malformed lines are
/// skipped with a warning rather than failing.
pub fn display_calls(paths: &WorkflowRunPaths, record: &Record) -> Result<Vec<AnswerLine>> {
    if record.display_log == 0 {
        return Ok(Vec::new());
    }
    let path = paths.calls(record.log.generation);
    let mut bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(io_err(&path)(source)),
    };
    if (bytes.len() as u64) < record.display_log {
        tracing::warn!(
            path = %path.display(),
            recorded = record.display_log,
            found = bytes.len(),
            "display call log is shorter than its record; ignoring it"
        );
        return Ok(Vec::new());
    }
    // The length fits in memory: the file it covers was just read whole.
    bytes.truncate(record.display_log as usize);
    decode_lines(&path, &bytes, true)
}

/// Every step of `record` in ascending number order: closed `workflow` calls from the display
/// call log, open steps from the record (winning over any stale display row of the same number),
/// and answered lines from the answers log (winning over both).
pub fn steps(paths: &WorkflowRunPaths, record: &Record) -> Result<Vec<Step>> {
    let mut merged = BTreeMap::new();
    for call in display_calls(paths, record)? {
        merged.insert(call.number, Step::Called(call));
    }
    for step in record.open.values() {
        merged.insert(step.number, Step::Open(step.clone()));
    }
    for answer in answers(paths, record)? {
        merged.insert(answer.number, Step::Answered(answer));
    }
    Ok(merged.into_values().collect())
}

fn decode_lines(path: &Path, bytes: &[u8], display_only: bool) -> Result<Vec<AnswerLine>> {
    let mut decoded = Vec::new();
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let wire: WireLine = match serde_json::from_slice(line) {
            Ok(wire) => wire,
            Err(error) if display_only => {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "skipping malformed workflow display call line"
                );
                continue;
            }
            Err(error) => return Err(json_err(path)(error)),
        };
        let settled = match wire.outcome {
            WireOutcome::Result(value) => Settled::Result(value),
            WireOutcome::Failure(value) => Settled::Failure(value),
            WireOutcome::ResultFile(file) => {
                let read = std::fs::read(&file)
                    .map_err(io_err(&file))
                    .and_then(|bytes| serde_json::from_slice(&bytes).map_err(json_err(&file)));
                match read {
                    Ok(value) => Settled::Result(value),
                    Err(error) if display_only => {
                        tracing::warn!(
                            path = %file.display(),
                            step = wire.number,
                            %error,
                            "skipping unreadable workflow call result sidecar"
                        );
                        Settled::Result(Value::Null)
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        let input = match (wire.input, wire.input_file) {
            (Some(value), _) => Some(value),
            (None, Some(file)) => {
                match std::fs::read(&file)
                    .map_err(io_err(&file))
                    .and_then(|bytes| serde_json::from_slice(&bytes).map_err(json_err(&file)))
                {
                    Ok(value) => Some(value),
                    Err(error) => {
                        tracing::warn!(
                            path = %file.display(),
                            step = wire.number,
                            %error,
                            "skipping unreadable workflow step input sidecar"
                        );
                        None
                    }
                }
            }
            (None, None) => None,
        };
        decoded.push(AnswerLine {
            number: wire.number,
            parent: wire.parent,
            block: wire.block,
            digest: wire.digest,
            phase: wire.phase,
            summary: wire.summary,
            opened: wire.opened,
            at: wire.at,
            input,
            attempts: wire.attempts,
            agent: wire.agent,
            seats: wire.seats,
            board: wire.board,
            at_timeout: wire.at_timeout,
            last_look: wire.last_look,
            dropped: wire.dropped,
            launch_refused: wire.launch_refused,
            settled,
        });
    }
    Ok(decoded)
}

/// The journal's entries the record covers.
pub fn journal(paths: &WorkflowRunPaths, record: &Record) -> Result<Vec<Entry>> {
    let bytes = covered(&paths.journal, record.journal)?;
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .map(|line| serde_json::from_slice(line).map_err(json_err(&paths.journal)))
        .collect()
}

fn covered(path: &Path, length: u64) -> Result<Vec<u8>> {
    let mut bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(source) => return Err(io_err(path)(source)),
    };
    if (bytes.len() as u64) < length {
        return Err(WorkflowRunStoreErr::Short {
            path: path.to_path_buf(),
            recorded: length,
            found: bytes.len() as u64,
        });
    }
    // The length fits in memory: the file it covers was just read whole.
    bytes.truncate(length as usize);
    Ok(bytes)
}

fn encode_lines(
    paths: &WorkflowRunPaths,
    generation: u32,
    lines: &[AnswerLine],
    is_call: bool,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for line in lines {
        let outcome = match &line.settled {
            Settled::Failure(value) => WireOutcome::Failure(value.clone()),
            Settled::Result(value) => {
                let text = serde_json::to_vec(value).map_err(json_err(&paths.home))?;
                if text.len() <= LINE_RESULT_CAP {
                    WireOutcome::Result(value.clone())
                } else {
                    let suffix = if is_call { "call.json" } else { "json" };
                    let file = spill_sidecar(paths, generation, line.number, suffix, &text)?;
                    WireOutcome::ResultFile(file)
                }
            }
        };
        let (input, input_file) = match &line.input {
            None => (None, None),
            Some(value) => {
                let text = serde_json::to_vec(value).map_err(json_err(&paths.home))?;
                if text.len() <= LINE_RESULT_CAP {
                    (Some(value.clone()), None)
                } else {
                    let suffix = if is_call {
                        "call.input.json"
                    } else {
                        "input.json"
                    };
                    let file = spill_sidecar(paths, generation, line.number, suffix, &text)?;
                    (None, Some(file))
                }
            }
        };
        let wire = WireLine {
            number: line.number,
            parent: line.parent,
            block: line.block.clone(),
            digest: line.digest.clone(),
            phase: line.phase.clone(),
            summary: line.summary.clone(),
            opened: line.opened,
            at: line.at,
            input,
            input_file,
            attempts: line.attempts,
            agent: line.agent.clone(),
            seats: line.seats.clone(),
            board: line.board.clone(),
            at_timeout: line.at_timeout.clone(),
            last_look: line.last_look.clone(),
            dropped: line.dropped.clone(),
            launch_refused: line.launch_refused,
            outcome,
        };
        serde_json::to_writer(&mut bytes, &wire).map_err(json_err(&paths.home))?;
        bytes.push(b'\n');
    }
    Ok(bytes)
}

fn spill_sidecar(
    paths: &WorkflowRunPaths,
    generation: u32,
    number: u64,
    suffix: &str,
    text: &[u8],
) -> Result<PathBuf> {
    let dir = paths.results();
    crate::disk::atomic::create_dir_all_mode(&dir, 0o700)?;
    let file = dir.join(format!("{generation}.{number}.{suffix}"));
    crate::disk::atomic::write_bytes_atomically(&file, text)?;
    Ok(file)
}

/// Cut `path` back to `recorded` bytes, refusing a shorter file, append `bytes`, sync, and
/// give the new length.
fn append_fitted(path: &Path, recorded: u64, bytes: &[u8]) -> Result<u64> {
    let found = match std::fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(source) => return Err(io_err(path)(source)),
    };
    if found < recorded {
        return Err(WorkflowRunStoreErr::Short {
            path: path.to_path_buf(),
            recorded,
            found,
        });
    }
    if found > recorded {
        crate::disk::atomic::truncate_file(path, recorded)?;
    }
    if bytes.is_empty() {
        return Ok(recorded);
    }
    crate::disk::atomic::append_record_bytes(path, bytes)?;
    crate::disk::atomic::sync_file_data(path)?;
    Ok(recorded + bytes.len() as u64)
}

/// Like [`append_fitted`] for the display call log: cuts torn tails past `recorded`, and starts
/// fresh at 0 instead of failing if the display log was removed or truncated externally.
fn append_display_fitted(path: &Path, recorded: u64, bytes: &[u8]) -> Result<u64> {
    let base = match std::fs::metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(source) => return Err(io_err(path)(source)),
        Ok(metadata) => {
            let found = metadata.len();
            if found < recorded {
                tracing::warn!(
                    path = %path.display(),
                    recorded,
                    found,
                    "display call log is shorter than its record; resetting it"
                );
                crate::disk::atomic::truncate_file(path, 0)?;
                0
            } else {
                if found > recorded {
                    crate::disk::atomic::truncate_file(path, recorded)?;
                }
                recorded
            }
        }
    };
    if bytes.is_empty() {
        return Ok(base);
    }
    crate::disk::atomic::append_record_bytes(path, bytes)?;
    crate::disk::atomic::sync_file_data(path)?;
    Ok(base + bytes.len() as u64)
}

/// The sealed outcome under `dir`, if one was published.
pub fn sealed(dir: &Path) -> Result<Option<Sealed>> {
    let path = dir.join("read.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(json_err(&path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(io_err(&path)(source)),
    }
}

/// Seal `from` at `dir`, whole or not at all: `read.json` holds `outcome`, and `workflow/`
/// the copy, `workflow.js` for a file or text. A copy published first by another process stands,
/// and is what this answers.
pub fn seal(dir: &Path, outcome: &Sealed, from: SealFrom<'_>) -> Result<Sealed> {
    let parent = dir.parent().unwrap_or(dir);
    crate::disk::atomic::create_dir_all_mode(parent, 0o700)?;
    let leaf = dir.file_name().unwrap_or_default().to_string_lossy();
    let staged = parent.join(format!(
        ".{leaf}.{}.{}",
        std::process::id(),
        uuid::Uuid::now_v7().simple()
    ));
    let result = stage(&staged, outcome, from).and_then(|()| {
        crate::disk::atomic::sync_tree(&staged)?;
        Ok(crate::disk::atomic::publish_staged_no_replace(
            &staged, dir,
        )?)
    });
    match result {
        Ok(()) => Ok(outcome.clone()),
        Err(WorkflowRunStoreErr::Atomic(crate::disk::atomic::AtomicErr::Exists { .. })) => {
            let _ = std::fs::remove_dir_all(&staged);
            sealed(dir)?.ok_or_else(|| io_err(dir)(io::ErrorKind::NotFound.into()))
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staged);
            Err(error)
        }
    }
}

fn stage(staged: &Path, outcome: &Sealed, from: SealFrom<'_>) -> Result<()> {
    std::fs::create_dir_all(staged).map_err(io_err(staged))?;
    let bytes = serde_json::to_vec_pretty(outcome).map_err(json_err(staged))?;
    let read = staged.join("read.json");
    std::fs::write(&read, bytes).map_err(io_err(&read))?;
    let copy = copy_dir(staged);
    let script = copy.join("workflow.js");
    match from {
        SealFrom::Refused => Ok(()),
        SealFrom::Text(text) => {
            std::fs::create_dir_all(&copy).map_err(io_err(&copy))?;
            std::fs::write(&script, text).map_err(io_err(&script))
        }
        SealFrom::File(file) => {
            std::fs::create_dir_all(&copy).map_err(io_err(&copy))?;
            std::fs::copy(file, &script).map_err(io_err(file))?;
            Ok(())
        }
        SealFrom::Dir(origin) => {
            let root = origin.canonicalize().map_err(io_err(origin))?;
            copy_tree(&root, &root, &copy, &mut Vec::new())
        }
    }
}

/// Copy `from` to `to`, following each link whose target resolves inside `root` and refusing
/// one that resolves outside it; a directory reached twice on one path is copied once.
fn copy_tree(root: &Path, from: &Path, to: &Path, seen: &mut Vec<PathBuf>) -> Result<()> {
    std::fs::create_dir_all(to).map_err(io_err(to))?;
    seen.push(from.to_path_buf());
    for entry in read_dir(from)? {
        let path = entry.path();
        let target = path.canonicalize().map_err(io_err(&path))?;
        if !target.starts_with(root) {
            return Err(WorkflowRunStoreErr::Link { link: path });
        }
        let into = to.join(entry.file_name());
        if target.is_dir() {
            if !seen.contains(&target) {
                copy_tree(root, &target, &into, seen)?;
            }
        } else {
            std::fs::copy(&target, &into).map_err(io_err(&target))?;
        }
    }
    seen.pop();
    Ok(())
}

#[cfg(test)]
impl Record {
    /// A live hand-started run at `checkout` with no open step: a fixture for readers' tests.
    pub(crate) fn sample(id: WorkflowRunId, checkout: &Path) -> Self {
        Self {
            version: VERSION,
            id,
            origin: Origin::Name("sample".to_owned()),
            checkout: checkout.to_path_buf(),
            args: None,
            engine: 1,
            bounds: Bounds {
                launches: 50,
                steps: 10_000,
                parallel: 8,
                timeout: None,
                expires: None,
                paused: None,
            },
            give_up: None,
            skip_capacity: false,
            launches: 0,
            files: 1,
            log: LogCursor {
                generation: 1,
                length: 0,
                lines: 0,
            },
            display_log: 0,
            journal: 0,
            covered: None,
            open: BTreeMap::new(),
            owed: Vec::new(),
            ended: None,
            created_at: Timestamp::UNIX_EPOCH,
            starter: Starter::Hand,
            booked_tier: None,
            parent_run: None,
            depth: 0,
            report: false,
        }
    }

    /// The run as fire `fire` of task `task` started it: a fixture for readers' tests.
    pub(crate) fn task_started(mut self, task: &str, fire: crate::ids::FireId) -> Self {
        self.starter = Starter::Task {
            task: task.to_owned(),
            fire,
            evidence: None,
            facts: Value::Null,
            manual: false,
            booked_by: Vec::new(),
            on: None,
            booked_tier: None,
        };
        self
    }

    /// Opens step `number` waiting on `work`: a fixture for readers' tests.
    pub(crate) fn with_step(mut self, number: u64, summary: &str, work: Work) -> Self {
        self.open.insert(
            number,
            OpenStep {
                number,
                parent: None,
                block: "agent".to_owned(),
                object: Value::Null,
                digest: String::new(),
                phase: None,
                summary: summary.to_owned(),
                opened: self.created_at,
                attempt: 1,
                expires: None,
                paused: None,
                work,
                last_look: None,
            },
        );
        self
    }
}

#[cfg(any(test, feature = "testkit"))]
pub(crate) mod testkit {
    use std::cell::Cell;

    thread_local! {
        static RECORD_READS: Cell<usize> = const { Cell::new(0) };
    }

    pub(super) fn record_read() {
        RECORD_READS.set(RECORD_READS.get() + 1);
    }

    pub fn record_reads() -> usize {
        RECORD_READS.get()
    }
}

#[cfg(test)]
mod tests;
