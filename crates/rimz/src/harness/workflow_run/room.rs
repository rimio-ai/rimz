//! The seam between a run and the world. The room carries facts and acts; every decision is the
//! engine's. No call that launches, stops, books, or starts a host is made while the engine holds
//! the workspace lock.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde_json::Value;

use crate::harness::block::BlockName;
use crate::ids::WorkflowRunId;
pub(crate) use crate::store::workflow_run::Pin;
use crate::store::workflow_run::{Process, Record, StepAgent, StepSeat, TimeoutSnapshot};

/// Whether the room would launch a step now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Admit {
    Go,
    /// Not now, for this reason: the profile's headroom, the machine's caps; with the kind of
    /// the machine gate's hold when that gate held it.
    Hold(String, Option<crate::ids::HoldKind>),
    /// Never, in this sentence.
    Refuse(String),
}

/// What a launch did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Launched {
    /// The launch ids it opened, the leader first, and an agent's handle.
    Started {
        launches: Vec<String>,
        handle: Option<String>,
    },
    /// Nothing was launched, for this reason.
    Refused(String),
    /// Whether anything was launched is not known.
    Unknown(String),
}

/// How a launch ended, when it left an ending.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ending {
    /// Its last message, and the answer it handed in.
    Completed {
        message: String,
        answer: Option<Value>,
    },
    Failed(String),
    Canceled(String),
}

/// A launch under a pin of the run, a launch a rebirth restored included.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Seen {
    pub pin: Pin,
    pub launch: String,
    pub handle: Option<String>,
    pub alive: bool,
    pub ending: Option<Ending>,
    /// When the launch's agent began waiting on the user (or the pass's `now` when the row carries
    /// no stamp); `None` when not waiting.
    pub asking: Option<Timestamp>,
}

/// One look at a condition: its truth, none when a key it needs is unread, and the reading of
/// every key it names, `None` for a key the look did not read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub truth: Option<bool>,
    pub readings: BTreeMap<String, Option<String>>,
}

/// Durable step facts read from the room off-lock right before a step settles or times out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct StepFacts {
    pub agent: Option<StepAgent>,
    pub seats: Vec<StepSeat>,
    pub board: Option<String>,
    pub at_timeout: Option<TimeoutSnapshot>,
}

pub(crate) trait Room {
    fn now(&self) -> Timestamp;
    /// The time zone a calendar `give_up` resolves in.
    fn zone(&self) -> jiff::tz::TimeZone;
    /// This process.
    fn me(&self) -> Process;
    fn alive(&self, process: &Process) -> bool;
    /// Whether the room would launch the agent or team step that `object` calls, as the script
    /// passed it, into `base` now: the call's profile or team decides its headroom, the machine's
    /// caps hold every launch, and a call the room can never launch is refused. A step that skips
    /// capacity (`skip`) is admitted, and still takes its turn at the machine's gate, so its
    /// launch restarts the machine stamp. `owner` is the installed workflow name that owns the
    /// step, or `None` when none does.
    fn admit(
        &self,
        block: BlockName,
        object: &Value,
        base: &Path,
        skip: bool,
        owner: Option<&str>,
    ) -> Admit;
    /// Launch an agent or a team as the script passed it, into `base`, under `pin`, with no
    /// calling agent: the run is its owner, and a checkout whose earlier agents have closed gets
    /// a fresh start. An agent's `schema` reaches the launch's call record; its `timeout` does
    /// not, since the run enforces it. `owner` is the installed workflow name that owns the step,
    /// or `None` when none does.
    fn launch(
        &self,
        block: BlockName,
        object: &Value,
        base: &Path,
        pin: &Pin,
        owner: Option<&str>,
    ) -> Launched;
    /// Every launch under a pin of `run`: each that carries the pin, and each seat of a team
    /// whose leader carries it.
    fn launches(&self, run: &WorkflowRunId) -> anyhow::Result<Vec<Seen>>;
    /// The leader's last message once the board of the team under `pin` has read done.
    fn board(&self, pin: &Pin) -> Option<String>;
    /// Durable facts for an `agent` or `team` step under `pin`, read off the workspace lock before
    /// any owed stop runs. When `timeout` is true, also captures the timeout snapshot.
    fn step_facts(&self, block: BlockName, pin: &Pin, timeout: bool) -> StepFacts;
    fn stop_launches(&self, launches: &[String]) -> anyhow::Result<()>;
    /// Stop `process`, or the group it leads, only while its identity still matches.
    fn kill(&self, process: &Process, group: bool) -> anyhow::Result<()>;
    /// Start a detached command host for the step under `pin`.
    fn start_host(&self, pin: &Pin) -> anyhow::Result<Process>;
    /// One look at the condition `when` from `dir`, for a watch that started at `since`: a forge
    /// reading taken before then reads nothing.
    fn look(&self, when: &str, dir: &Path, since: Timestamp) -> Look;
    /// Book a `schedule` call for the run: the booking's id, or the sentence that refuses it.
    /// `base` is the step body's working directory; `owner` is the installed workflow name that
    /// owns the step, or `None` when none does.
    fn book(
        &self,
        run: &WorkflowRunId,
        object: &Value,
        base: &Path,
        owner: Option<&str>,
    ) -> Result<String, String>;
    /// The directory of the installed workflow `name` and whether it resolved to a repository
    /// workflow folder, or the refusal sentence when lookup fails (for example a held repository
    /// workflow with no fallback, a pack conflict, or an unreadable lookup).
    fn installed(&self, name: &str) -> Result<Option<(PathBuf, bool)>, String>;
    /// Whether `path` lands under the project's `.rimz/workflows/` directory and is admitted by
    /// project trust: `Ok(false)` outside `.rimz/workflows/`, `Ok(true)` inside a trusted
    /// claiming repository workflow folder, or `Err(refusal)` when held, unreadable, or outside
    /// any trusted claiming folder.
    fn check_repo_path(&self, path: &Path) -> Result<bool, String> {
        let _ = path;
        Ok(false)
    }
    /// What the environment of each command of the run `record` adds, beside the step's own:
    /// the room's pin and saved terminal PATH, and a task-started run's fire. Read under the
    /// lock, so it reads only the record and the room's workspace record.
    fn env(&self, record: &Record) -> Vec<(String, String)> {
        let _ = record;
        Vec::new()
    }
    /// The run's record moved from `before` to `after` in one publish, which answered the calls
    /// numbered `settled`: what the room records or reports of a settled step or an ending is
    /// its own.
    fn published(&self, before: &Record, after: &Record, settled: &[u64]) {
        let _ = (before, after, settled);
    }
}
