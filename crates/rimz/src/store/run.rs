use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::os::unix::net::UnixDatagram as StdUnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::agents::PermissionMode;
use crate::disk::atomic::write_temp_then_rename;
use crate::disk::parse_cache::{FileStamp, read_stamped_bytes};
use crate::disk::paths::RuntimePaths;
use crate::ids::{AgentKind, AgentSessionId, PaneId, RunId, WorkspaceId};

#[derive(Debug, thiserror::Error)]
pub enum RunStoreErr {
    #[error("run {0} not found")]
    NotFound(RunId),
    #[error(transparent)]
    Atomic(#[from] crate::disk::atomic::AtomicErr),
    #[error(transparent)]
    Lock(#[from] crate::disk::lock::LockErr),
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("json parse error on {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("run {run_id} is {actual}; expected {expected}")]
    InvalidStatus {
        run_id: RunId,
        actual: &'static str,
        expected: &'static str,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunLifecycle {
    #[default]
    Turn,
    Session,
}

impl RunLifecycle {
    fn is_turn(&self) -> bool {
        *self == Self::Turn
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Pending,
    Running,
    Completed,
    Failed,
    VerifyFailed,
    TimedOut,
    BudgetExceeded,
    Canceled,
}

impl RunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::VerifyFailed => "verify_failed",
            Self::TimedOut => "timed_out",
            Self::BudgetExceeded => "budget_exceeded",
            Self::Canceled => "canceled",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::VerifyFailed => "verify failed",
            Self::TimedOut => "timed out",
            Self::BudgetExceeded => "budget exceeded",
            Self::Canceled => "canceled",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::Failed
                | Self::VerifyFailed
                | Self::TimedOut
                | Self::BudgetExceeded
                | Self::Canceled
        )
    }

    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Completed => 0,
            Self::Failed => 1,
            Self::VerifyFailed => 123,
            Self::Canceled => 130,
            Self::BudgetExceeded => 125,
            Self::TimedOut | Self::Pending | Self::Running => 124,
        }
    }

    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Failed)
    }
}

pub use crate::agents::ReportTo;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunVerify {
    pub cmd: String,
    pub attempts: u32,
    pub passed: bool,
    pub code: Option<i32>,
    pub timed_out: bool,
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerRun {
    pub launch_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened_by: Vec<crate::ids::MessageId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamRun {
    pub launch_id: AgentSessionId,
    pub instance: crate::ids::TeamInstanceId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FollowUpTurn {
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EarlierAnswer {
    pub ordinal: u32,
    pub status: RunStatus,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_tail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_failure: Option<LimitFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<CancelReason>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened_by: Vec<crate::ids::MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_message_id: Option<crate::ids::MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_at: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancelReason {
    ParentEnded,
}

impl CancelReason {
    pub const fn label(self) -> &'static str {
        match self {
            Self::ParentEnded => "its parent agent ended",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSession {
    pub agent_id: AgentSessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParkCause {
    Wait,
    WakeInFlight,
    Subagents,
    Team,
    SoftCompact,
    Message,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultReminder {
    pub message_id: crate::ids::MessageId,
    pub spent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitHold {
    pub activity: Timestamp,
    pub since: Timestamp,
    pub until: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitFailure {
    pub cause: LimitFailureCause,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refill_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refill_stated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitFailureCause {
    BeyondHoldLimit,
    RefillKnown,
    Refilled,
    RefillUnknown,
    ContinueFailed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: RunId,
    pub workspace_id: WorkspaceId,
    pub kind: AgentKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<AgentSessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_process_start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_sessions: Vec<RunSession>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_tail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_failure: Option<LimitFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<CancelReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_task: Option<String>,
    #[serde(
        default,
        deserialize_with = "lenient_fire",
        skip_serializing_if = "Option::is_none"
    )]
    pub loop_fire: Option<crate::ids::FireId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_step: Option<crate::store::workflow_run::Pin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<RunVerify>,
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "RunLifecycle::is_turn")]
    pub lifecycle: RunLifecycle,
    #[serde(flatten, with = "crate::agents::definition::durable_permission_mode")]
    pub permission_mode: PermissionMode,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub self_cleanup: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub subagent: bool,
    #[serde(default, skip_serializing_if = "ReportTo::is_launcher")]
    pub report_to: ReportTo,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub follow_ups: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<FollowUpTurn>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened_by: Vec<crate::ids::MessageId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_answers: Vec<EarlierAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<PeerRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<TeamRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_message_id: Option<crate::ids::MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    pub prompt: String,
    pub worktree_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    pub started_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<Timestamp>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::utils::time::duration_serde::optional"
    )]
    pub timeout: Option<Duration>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::utils::time::duration_serde::optional"
    )]
    pub grace: Option<Duration>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "crate::utils::time::duration_serde::list"
    )]
    pub warn: Vec<Duration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_notice_at: Option<Timestamp>,
    pub updated_at: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_on: Option<ParkCause>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parked_on_ask: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub park_noticed_activity: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_hold: Option<LimitHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall_noticed_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_opened_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handed_over_from: Option<PaneId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_reminder: Option<ResultReminder>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunPromptOrigin {
    Parent,
    Harness,
    Human,
}

pub struct AnswerClaim<'a> {
    pub ordinal: u32,
    pub report: Option<&'a crate::ids::MessageId>,
    pub joined: Option<Timestamp>,
    pub owed: bool,
    pub earlier: Option<&'a EarlierAnswer>,
}

fn lenient_fire<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<crate::ids::FireId>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw.and_then(|raw| crate::ids::FireId::parse(&raw).ok()))
}

impl RunRecord {
    pub(crate) fn pending_result_reminder(&self) -> Option<&crate::ids::MessageId> {
        self.result_reminder
            .as_ref()
            .filter(|reminder| {
                !reminder.spent
                    && !self.status.is_terminal()
                    && self.parked_at.is_some()
                    && self.parked_on == Some(ParkCause::Message)
                    && !self.parked_on_ask
            })
            .map(|reminder| &reminder.message_id)
    }

    pub fn superseded_in(&self, pane: &PaneId) -> bool {
        self.handed_over_from.as_ref().is_some_and(|from| {
            from == pane || self.pane_id.as_ref().is_some_and(|bound| bound != pane)
        })
    }

    pub fn answer_claims(&self) -> impl Iterator<Item = AnswerClaim<'_>> {
        self.earlier_answers
            .iter()
            .map(|answer| {
                (
                    answer.ordinal,
                    answer.report_message_id.as_ref(),
                    answer.joined_at,
                    Some(answer),
                )
            })
            .chain(self.status.is_terminal().then_some((
                self.follow_ups + 1,
                self.report_message_id.as_ref(),
                self.joined_at,
                None,
            )))
            .map(|(ordinal, report, joined, earlier)| AnswerClaim {
                ordinal,
                report,
                joined,
                owed: self.report_to == ReportTo::Launcher && report.is_none() && joined.is_none(),
                earlier,
            })
    }

    pub fn owes_report(&self) -> bool {
        self.status.is_terminal() && self.answer_claims().any(|claim| claim.owed)
    }

    pub fn answer_started_at(&self) -> Timestamp {
        self.follow_up
            .as_ref()
            .map_or(self.started_at, |turn| turn.started_at)
    }

    pub(crate) fn prompt_origin(&self) -> RunPromptOrigin {
        match (
            self.subagent || self.peer.is_some() || self.team.is_some(),
            self.loop_fire.is_some() || self.loop_task.is_some(),
        ) {
            (true, _) => RunPromptOrigin::Parent,
            (false, true) => RunPromptOrigin::Harness,
            (false, false) if self.reader.is_some() => RunPromptOrigin::Parent,
            (false, false) => RunPromptOrigin::Human,
        }
    }

    pub(crate) fn agent_launch_id(&self) -> Option<&AgentSessionId> {
        self.launch_id
            .as_ref()
            .or(self.peer.as_ref().map(|peer| &peer.launch_id))
            .or(self.team.as_ref().map(|team| &team.launch_id))
    }

    pub fn matches_agent(&self, agent: &crate::agents::AgentState) -> bool {
        if let Some(peer) = &self.peer {
            return agent.launch_id.as_ref() == Some(&peer.launch_id)
                || agent.agent_id == peer.launch_id
                || (self.kind == agent.kind && self.agent_id.as_ref() == Some(&agent.agent_id));
        }
        if let Some(team) = &self.team {
            return agent.launch_id.as_ref() == Some(&team.launch_id)
                || agent.agent_id == team.launch_id;
        }
        if let Some(launch) = &self.launch_id {
            return agent.launch_id.as_ref() == Some(launch) || &agent.agent_id == launch;
        }
        if self.kind != agent.kind {
            return false;
        }
        self.agent_id.as_ref() == Some(&agent.agent_id)
            || agent
                .name
                .as_ref()
                .is_some_and(|name| self.agent_name.as_ref() == Some(name))
    }

    pub(crate) fn matches_stopped_agent(&self, agent: &crate::agents::AgentState) -> bool {
        self.matches_agent(agent)
            && (self.launch_id.is_some()
                || self.agent_id.as_ref() == Some(&agent.agent_id)
                || self.completed_at.is_none_or(|completed_at| {
                    agent
                        .registered_at
                        .is_some_and(|registered_at| registered_at <= completed_at)
                }))
    }

    pub fn new(
        workspace_id: WorkspaceId,
        kind: AgentKind,
        permission_mode: PermissionMode,
        prompt: String,
        worktree_path: PathBuf,
    ) -> Self {
        let now = Timestamp::now();
        Self {
            run_id: RunId::new(),
            workspace_id,
            kind,
            agent_id: None,
            agent_name: None,
            launch_id: None,
            reader: None,
            pane_id: None,
            provider_pid: None,
            provider_process_start: None,
            transcript_path: None,
            earlier_sessions: Vec::new(),
            failure_tail: None,
            limit_failure: None,
            cancel_reason: None,
            retry_of: None,
            loop_task: None,
            loop_fire: None,
            workflow_step: None,
            verify: None,
            status: RunStatus::Pending,
            lifecycle: RunLifecycle::Turn,
            permission_mode,
            keep: false,
            self_cleanup: false,
            subagent: false,
            report_to: ReportTo::Launcher,
            follow_ups: 0,
            follow_up: None,
            opened_by: Vec::new(),
            earlier_answers: Vec::new(),
            peer: None,
            team: None,
            turn: None,
            joined_at: None,
            report_message_id: None,
            budget: None,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            prompt,
            worktree_path,
            last_message: None,
            started_at: now,
            deadline_at: None,
            timeout: None,
            grace: None,
            warn: Vec::new(),
            deadline_notice_at: None,
            updated_at: now,
            completed_at: None,
            parked_at: None,
            parked_on: None,
            parked_on_ask: false,
            parked_answer: None,
            park_noticed_activity: None,
            limit_hold: None,
            stall_noticed_at: None,
            interrupted_at: None,
            turn_opened_at: None,
            handed_over_from: None,
            result_file: None,
            result_reminder: None,
        }
    }

    pub(crate) fn mark_terminal(&mut self, status: RunStatus, now: Timestamp) -> bool {
        debug_assert!(status.is_terminal());
        if self.status.is_terminal() {
            return false;
        }
        self.status = status;
        self.completed_at = Some(now);
        self.parked_at = None;
        self.parked_on = None;
        self.parked_on_ask = false;
        self.updated_at = now;
        true
    }
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WakeupFrame {
    RunCompleted {
        workspace_id: WorkspaceId,
        run_id: RunId,
        status: RunStatus,
    },
}

pub(crate) fn run_socket_path(rt: &RuntimePaths, run_id: &RunId) -> PathBuf {
    rt.sock_dir.join(format!("run.{}.sock", run_id.short()))
}

pub fn run_waiter_is_live(rt: &RuntimePaths, run_id: &RunId) -> std::io::Result<bool> {
    let probe = StdUnixDatagram::unbound()?;
    match probe.connect(run_socket_path(rt, run_id)) {
        Ok(()) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

pub fn wake_run(rt: &RuntimePaths, record: &RunRecord) {
    let target = run_socket_path(rt, &record.run_id);
    if !target.exists() {
        return;
    }
    // String ids and a unit status enum cannot fail JSON serialization.
    let payload = serde_json::to_vec(&WakeupFrame::RunCompleted {
        workspace_id: record.workspace_id.clone(),
        run_id: record.run_id.clone(),
        status: record.status,
    })
    .expect("run wake frame is JSON-serializable");
    let sender = match StdUnixDatagram::unbound() {
        Ok(sender) => sender,
        Err(error) => {
            debug!(%error, "run wake: creating sender socket failed");
            return;
        }
    };
    if let Err(error) = sender.set_nonblocking(true) {
        debug!(%error, "run wake: making sender socket non-blocking failed");
        return;
    }
    if let Err(error) = sender.send_to(&payload, &target) {
        debug!(?target, %error, "run wake: send_to failed (waiter may have exited)");
    }
}

type Result<T> = std::result::Result<T, RunStoreErr>;

pub(crate) type RunListing = Arc<[RunRecord]>;

#[derive(Default)]
struct RunListingCache {
    files: HashMap<PathBuf, (FileStamp, usize)>,
    listing: Option<RunListing>,
    directory: Option<(FileStamp, SystemTime)>,
}

enum ListedRecord {
    Cached(usize),
    Parsed(Box<RunRecord>),
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
struct TerminalRuns {
    files: BTreeMap<String, FileStamp>,
}

#[derive(Default)]
struct OpenRunsCache {
    persisted: Option<TerminalRuns>,
    directory: Option<(FileStamp, SystemTime)>,
    open: Option<Vec<RunRecord>>,
}

thread_local! {
    static RUN_LISTINGS: RefCell<HashMap<PathBuf, RunListingCache>> = RefCell::new(HashMap::new());
    static OPEN_RUN_LISTINGS: RefCell<HashMap<PathBuf, OpenRunsCache>> =
        RefCell::new(HashMap::new());
}

pub(super) fn run_path(runs_dir: &Path, run_id: &RunId) -> PathBuf {
    runs_dir.join(format!("{run_id}.json"))
}

#[must_use = "durability barrier; check the result"]
pub(crate) fn write(runs_dir: &Path, record: &RunRecord) -> Result<()> {
    write_temp_then_rename(&run_path(runs_dir, &record.run_id), record)?;
    Ok(())
}

pub(crate) fn load(runs_dir: &Path, run_id: &RunId) -> Result<RunRecord> {
    let path = run_path(runs_dir, run_id);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Err(RunStoreErr::NotFound(run_id.clone()));
        }
        Err(source) => return Err(RunStoreErr::Io { path, source }),
    };
    serde_json::from_slice(&bytes).map_err(|source| RunStoreErr::Json { path, source })
}

pub(crate) fn open_listing(runs_dir: &Path, terminal_cache: &Path) -> Result<Vec<RunRecord>> {
    OPEN_RUN_LISTINGS.with(|caches| {
        let mut caches = caches.borrow_mut();
        let cache = caches.entry(runs_dir.to_path_buf()).or_default();
        cache.refresh(runs_dir, terminal_cache)
    })
}

pub(crate) fn listing(runs_dir: &Path) -> Result<RunListing> {
    RUN_LISTINGS.with(|caches| {
        let mut caches = caches.borrow_mut();
        let cache = caches.entry(runs_dir.to_path_buf()).or_default();
        cache.refresh(runs_dir)
    })
}

fn scan_run_files(
    runs_dir: &Path,
    mut visit: impl FnMut(PathBuf, FileStamp) -> Result<()>,
) -> Result<()> {
    for entry in read_runs_dir(runs_dir)?.into_iter().flatten() {
        let entry = entry.map_err(|source| RunStoreErr::Io {
            path: runs_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => return Err(RunStoreErr::Io { path, source }),
        };
        visit(path, FileStamp::from_metadata(&metadata))?;
    }
    Ok(())
}

fn decode_listed_record(path: &Path, bytes: &[u8]) -> Result<RunRecord> {
    #[cfg(any(test, feature = "testkit"))]
    testkit::record_read();
    serde_json::from_slice(bytes).map_err(|source| RunStoreErr::Json {
        path: path.to_path_buf(),
        source,
    })
}

impl RunListingCache {
    fn read_entry(
        &self,
        path: &Path,
        stamp: FileStamp,
    ) -> Result<Option<(FileStamp, ListedRecord)>> {
        if let Some((old_stamp, index)) = self.files.get(path)
            && *old_stamp == stamp
        {
            return Ok(Some((stamp, ListedRecord::Cached(*index))));
        }
        let (read_stamp, bytes) = match read_stamped_bytes(path) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(RunStoreErr::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        #[cfg(test)]
        super::sidecar::testkit::record_parse_read();
        let record = decode_listed_record(path, &bytes)?;
        Ok(Some((read_stamp, ListedRecord::Parsed(Box::new(record)))))
    }

    fn refresh(&mut self, runs_dir: &Path) -> Result<RunListing> {
        let scan_started = SystemTime::now();
        let directory = directory_stamp(runs_dir).map_err(|source| RunStoreErr::Io {
            path: runs_dir.to_path_buf(),
            source,
        })?;
        if directory_unchanged(self.directory, directory)
            && let Some(listing) = &self.listing
        {
            return Ok(listing.clone());
        }
        #[cfg(test)]
        super::sidecar::testkit::record_enumeration();
        let mut found = Vec::new();
        let mut changed = false;
        scan_run_files(runs_dir, |path, stamp| {
            #[cfg(test)]
            super::sidecar::testkit::record_stat();
            let Some((entry_stamp, listed)) = self.read_entry(&path, stamp)? else {
                return Ok(());
            };
            if matches!(listed, ListedRecord::Parsed(_)) {
                changed = true;
            }
            found.push((path, entry_stamp, listed));
            Ok(())
        })?;
        changed |= found.len() != self.files.len();
        self.directory = directory.map(|stamp| (stamp, scan_started));
        if !changed && let Some(listing) = &self.listing {
            return Ok(listing.clone());
        }
        let previous = self.listing.as_deref().unwrap_or_default();
        let mut rows: Vec<_> = found
            .into_iter()
            .map(|(path, stamp, listed)| {
                let record = match listed {
                    ListedRecord::Cached(index) => previous[index].clone(),
                    ListedRecord::Parsed(record) => *record,
                };
                (path, stamp, record)
            })
            .collect();
        rows.sort_by_key(|(_, _, record)| std::cmp::Reverse(record.updated_at));
        let mut files = HashMap::with_capacity(rows.len());
        let records: Vec<_> = rows
            .into_iter()
            .enumerate()
            .map(|(index, (path, stamp, record))| {
                files.insert(path, (stamp, index));
                record
            })
            .collect();
        let listing: RunListing = records.into();
        self.files = files;
        self.listing = Some(listing.clone());
        Ok(listing)
    }
}

impl OpenRunsCache {
    fn refresh(&mut self, runs_dir: &Path, terminal_cache: &Path) -> Result<Vec<RunRecord>> {
        let scan_started = SystemTime::now();
        let directory = directory_stamp(runs_dir).map_err(|source| RunStoreErr::Io {
            path: runs_dir.to_path_buf(),
            source,
        })?;
        if directory_unchanged(self.directory, directory)
            && let Some(open) = &self.open
        {
            return Ok(open.clone());
        }
        let persisted = self
            .persisted
            .get_or_insert_with(|| crate::disk::atomic::read_json_cache(terminal_cache));
        let mut terminal = TerminalRuns::default();
        let mut open = Vec::new();
        scan_run_files(runs_dir, |path, stamp| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned);
            if let Some(name) = &name
                && persisted.files.get(name) == Some(&stamp)
            {
                terminal.files.insert(name.clone(), stamp);
                return Ok(());
            }
            let (stamp, bytes) = match read_stamped_bytes(&path) {
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(source) => return Err(RunStoreErr::Io { path, source }),
            };
            let record = decode_listed_record(&path, &bytes)?;
            match name {
                Some(name) if record.status.is_terminal() => {
                    terminal.files.insert(name, stamp);
                }
                _ if record.status.is_terminal() => {}
                _ => open.push(record),
            }
            Ok(())
        })?;
        self.directory = directory.map(|stamp| (stamp, scan_started));
        if *persisted != terminal {
            if let Err(error) =
                crate::disk::atomic::write_temp_then_rename_cache(terminal_cache, &terminal)
            {
                debug!(%error, "run listing: terminal cache write failed");
            }
            *persisted = terminal;
        }
        open.sort_by_key(|record| std::cmp::Reverse(record.updated_at));
        self.open = Some(open.clone());
        Ok(open)
    }
}

pub(super) fn directory_stamp(runs_dir: &Path) -> io::Result<Option<FileStamp>> {
    match fs::metadata(runs_dir) {
        Ok(metadata) => Ok(Some(FileStamp::from_metadata(&metadata))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(source),
    }
}

pub(super) fn directory_unchanged(
    previous: Option<(FileStamp, SystemTime)>,
    directory: Option<FileStamp>,
) -> bool {
    previous.is_some_and(|(stamp, previous_scan)| {
        directory == Some(stamp)
            && previous_scan
                .duration_since(
                    UNIX_EPOCH + Duration::new(stamp.modified_secs, stamp.modified_nanos),
                )
                .is_ok_and(|age| age >= Duration::from_secs(2))
    })
}

fn read_runs_dir(runs_dir: &Path) -> Result<Option<fs::ReadDir>> {
    match fs::read_dir(runs_dir) {
        Ok(entries) => Ok(Some(entries)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(RunStoreErr::Io {
            path: runs_dir.to_path_buf(),
            source,
        }),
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
