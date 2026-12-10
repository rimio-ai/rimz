//! Supervised, peer, team and session run transitions, responses, and cancellation.

mod peer;
pub mod report;
pub mod result_file;
mod team;
pub use peer::{
    create_peer_prompt, describes_latest_turn, fail_peer_run, fail_peer_turn, open_peer_run,
    peer_can_report, record_run_delivery, time_out_idle_peer,
};
pub(super) use team::team_report_on_flip;
pub use team::{
    TeamReportOutcome, open_team_run, open_team_run_for, reopen_team_run, report_team_run,
    report_team_timeout, settle_team_run,
};

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jiff::Timestamp;
use serde::Serialize;

use crate::agents::capabilities::SESSION_STEP_REFUSED;
use crate::agents::lifecycle::TerminalDisposition;
use crate::agents::{
    AgentDefinition, AgentLifecycleObservation, LifecycleSignal, PermissionMode, TurnPhase,
};
use crate::agents::{AgentState, AgentStatus};
use crate::diag::DiagSink;
use crate::diag::record::{DiagEvent, StrandDropReason, StrandOwnerLiveness, StrandVerdictOutcome};
use crate::disk::lock::WorkspaceLock;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::harness::owed::{OwedReading, OwedWake, read_owed_wake};
use crate::ids::{AgentSessionId, PaneId, RunId};
use crate::pane::RuntimeOwner;
use crate::proc::ProcessLiveness;
use crate::store::run::{
    CancelReason, EarlierAnswer, FollowUpTurn, ParkCause, ReportTo, RunLifecycle, RunRecord,
    RunSession, RunStatus, RunStoreErr, RunVerify,
};
use crate::store::{
    Store,
    runtime::{RuntimeDropReason, owner_liveness},
    snapshot::{SidebarSnapshot, find_agent},
};

const FAILURE_TAIL_CAP: usize = 4 * 1024;
const STRANDED_PARK_REASON: &str =
    "parked on a wake that never arrived: no armed wait, no wake in flight, no live subagents";

type Result<T> = std::result::Result<T, RunStoreErr>;

#[derive(Debug, thiserror::Error)]
pub enum ResponsePublishErr {
    #[error(transparent)]
    Atomic(#[from] crate::disk::atomic::AtomicErr),
    #[error("accessing subagent response {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Host path of this run's current-turn response, in its reader's `out/`
/// directory: the launcher's, or the run's own agent's when none launched it. A peer or team
/// run is named by its stored turn, or by its run id when written before turns were stored.
pub fn response_path(paths: &StatePaths, record: &RunRecord) -> Option<PathBuf> {
    let name = record.agent_name.as_deref()?;
    if record.peer.is_none() && record.team.is_none() {
        return earlier_response_path(paths, record, record.follow_ups + 1);
    }
    let Some(turn) = record.turn else {
        return Some(response_file(
            paths,
            record,
            name,
            &format!("{name}.{}", record.run_id),
        ));
    };
    earlier_response_path(paths, record, turn)
}

/// Host path of this run's response to turn `ordinal` (1 is the first).
pub fn earlier_response_path(
    paths: &StatePaths,
    record: &RunRecord,
    ordinal: u32,
) -> Option<PathBuf> {
    let name = record.agent_name.as_deref()?;
    let stem = if ordinal == 1 {
        name.to_owned()
    } else {
        format!("{name}.{ordinal}")
    };
    Some(response_file(paths, record, name, &stem))
}

/// The turn a new peer or team record of `record`'s reader and agent name takes: one past the
/// highest turn a retained record answering in the same file series holds, else 1. A record with
/// no stored turn holds its own answers from `<name>.output` up (a subagent, or an agent's own
/// `-p` run), unless it is a peer or team record from before turns were stored, whose file is
/// named by its run id. The caller holds the workspace lock, so two creators never take one turn.
fn next_turn(paths: &StatePaths, record: &RunRecord) -> Result<u32> {
    fn reader(run: &RunRecord) -> Option<&str> {
        run.reader.as_deref().or(run.agent_name.as_deref())
    }
    let highest = listing(paths)?
        .iter()
        .filter(|run| run.agent_name == record.agent_name && reader(run) == reader(record))
        .map(|run| match run.turn {
            Some(turn) => turn,
            None if run.peer.is_some() || run.team.is_some() => 0,
            None => run.follow_ups + 1,
        })
        .max()
        .unwrap_or(0);
    Ok(highest + 1)
}

fn response_file(paths: &StatePaths, record: &RunRecord, name: &str, stem: &str) -> PathBuf {
    paths
        .out_reader_dir(Some(record.reader.as_deref().unwrap_or(name)))
        .join(format!("{stem}.output"))
}

/// Ensure the captured response, leaving identical files untouched and removing stale empty
/// answers.
pub fn publish_response(
    paths: &StatePaths,
    record: &RunRecord,
) -> std::result::Result<Option<PathBuf>, ResponsePublishErr> {
    let Some(path) = response_path(paths, record) else {
        return Ok(None);
    };
    let io_error = |source| ResponsePublishErr::Io {
        path: path.clone(),
        source,
    };
    let Some(message) = record
        .last_message
        .as_deref()
        .filter(|message| !message.is_empty())
    else {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_error(err)),
        }
        return Ok(None);
    };
    let mut bytes = message.as_bytes().to_vec();
    if !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    match std::fs::read(&path) {
        Ok(existing) if existing == bytes => return Ok(Some(path)),
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(io_error(err)),
    }
    for dir in [
        paths.out_dir.as_path(),
        path.parent().unwrap_or(&paths.out_dir),
    ] {
        crate::disk::paths::ensure_private_runtime_dir(dir)
            .map_err(|err| io_error(std::io::Error::other(err)))?;
    }
    crate::disk::atomic::write_bytes_atomically(&path, &bytes)?;
    Ok(Some(path))
}

/// Typed cancellation signal shared between CLI signal handlers and the
/// supervised-run waiter.
#[derive(Clone, Debug, Default)]
pub struct RunCancellation {
    requested: Arc<AtomicBool>,
}

/// The turns a verified run gets when its request sets no `max_attempts`.
pub const VERIFY_MAX_ATTEMPTS_DEFAULT: u32 = 3;

/// Command-neutral input for one supervised turn.
#[derive(Clone, Debug)]
pub struct SupervisedRunRequest {
    pub spec: String,
    pub prompt: String,
    pub description: Option<String>,
    pub worktree: Option<String>,
    /// Cut a created worktree with `LaunchBase::Team` rather than `LaunchBase::Configured`.
    pub from_trunk: bool,
    pub existing: bool,
    pub cwd: Option<PathBuf>,
    pub add_dirs: Vec<PathBuf>,
    pub empty_dir: bool,
    pub channel: Option<String>,
    pub name: Option<String>,
    pub background: bool,
    /// Let the in-pane wrapper reclaim the provider and pane from the durable
    /// run outcome, independently of the launching process.
    pub self_cleanup_on_completion: bool,
    /// Apply provider-native delegation restrictions to a `rimz subagents`
    /// child.
    pub subagent: bool,
    /// Resolve the spec from `[subagents.profiles]` (`--subagent-profile`) as a top-level
    /// launch: no child treatment applies.
    pub subagent_profile: bool,
    pub force_new_tab: bool,
    pub agent_shell_persistence: crate::harness::launch::AgentShellPersistence,
    pub permission_mode: Option<PermissionMode>,
    /// The launch's `--isolation` override; a subagent without one inherits
    /// its parent's.
    pub isolation: Option<crate::config::Isolation>,
    pub harness: Option<crate::agents::Runtime>,
    pub tier: Option<crate::config::tiers::ModelTier>,
    pub model: Option<String>,
    pub system_prompt_file: Option<PathBuf>,
    pub append_system_prompt_files: Vec<PathBuf>,
    pub effort: Option<String>,
    /// `--fast` / `--no-fast`; `None` keeps the profile's value.
    pub fast: Option<bool>,
    pub budget: Option<crate::harness::budget::BudgetSpec>,
    pub max_turns: Option<u32>,
    pub timeout: Option<std::time::Duration>,
    /// `None` takes `[agents.subagents] warn` on a subagent launch; an empty list disables
    /// warnings.
    pub warn: Option<Vec<std::time::Duration>>,
    pub grace: Option<std::time::Duration>,
    pub keep: bool,
    /// Explicit `--report` / `report` flag from the caller, kept separate from resolved
    /// `report_to` for relaunch suggestions and shell-launch notes.
    pub report: Option<bool>,
    pub report_to: ReportTo,
    pub retries: u32,
    pub verify: Option<String>,
    pub max_attempts: Option<u32>,
    pub loop_task: Option<String>,
    /// The loop fire this launch was made under, stamped on its run and its agent.
    pub loop_fire: Option<crate::ids::FireId>,
    /// The booking chain of the loop task whose check launched this run, stamped on its agent.
    pub loop_booked_by: Vec<crate::agents::LaunchedBy>,
    pub loop_on: Option<crate::config::CheckOn>,
    /// The step of a script's run this launch is made for, stamped on its run.
    pub workflow_step: Option<crate::store::workflow_run::Pin>,
    /// The composed or replayed reminder section every attempt's pane request carries.
    pub reminder_section: Option<crate::harness::launch::ReminderSection>,
    pub passthrough: Vec<String>,
    /// Managed-account state: pending inputs, unsupported selection, unresolved
    /// exact selection, or one proven binding.
    pub managed_launch: crate::agents::ManagedLaunchState,
    /// The account the launch runs under; a subagent on the room default
    /// inherits its same-kind parent's.
    pub login: crate::store::writer::LaunchLogin,
    /// The loop throttle turn this launch holds; the launch commit reports it.
    pub throttle_turn: Option<crate::harness::throttle::Turn>,
    /// What an `agent` call asks of the launch beyond opening it.
    pub call: Option<crate::harness::call::CallSpec>,
    /// Run a team seat alone, outside any team run, as `rimz agents <team.role> --stay false`
    /// does; an `agent` call's `stay: false` refuses one.
    pub team_seat_alone: bool,
}

impl SupervisedRunRequest {
    /// A launch a script's run makes for its step: it has no agent caller, and a trust problem
    /// refuses it rather than asking.
    pub fn for_workflow(&self) -> bool {
        self.workflow_step.is_some()
    }

    pub fn new(
        spec: String,
        prompt: String,
        permission_mode: Option<PermissionMode>,
        managed_launch: crate::agents::ManagedLaunchState,
    ) -> Self {
        Self {
            spec,
            prompt,
            description: None,
            worktree: None,
            from_trunk: false,
            existing: false,
            cwd: None,
            add_dirs: Vec::new(),
            empty_dir: false,
            channel: None,
            name: None,
            background: false,
            self_cleanup_on_completion: false,
            subagent: false,
            subagent_profile: false,
            force_new_tab: false,
            agent_shell_persistence: crate::harness::launch::AgentShellPersistence::Room,
            permission_mode,
            isolation: None,
            harness: None,
            tier: None,
            model: None,
            system_prompt_file: None,
            append_system_prompt_files: Vec::new(),
            effort: None,
            fast: None,
            budget: None,
            max_turns: None,
            timeout: None,
            warn: None,
            grace: None,
            keep: false,
            report: None,
            report_to: ReportTo::Launcher,
            retries: 0,
            verify: None,
            max_attempts: None,
            loop_task: None,
            loop_fire: None,
            loop_booked_by: Vec::new(),
            loop_on: None,
            workflow_step: None,
            reminder_section: None,
            passthrough: Vec::new(),
            managed_launch,
            login: crate::store::writer::LaunchLogin::RoomDefault,
            throttle_turn: None,
            call: None,
            team_seat_alone: false,
        }
    }

    /// A subagent launch: a background child of its caller that cleans up after itself and
    /// reports to it, with every other field as `new` leaves it.
    pub fn subagent(spec: String, prompt: String) -> Self {
        Self {
            background: true,
            self_cleanup_on_completion: true,
            subagent: true,
            report_to: ReportTo::Launcher,
            ..Self::new(
                spec,
                prompt,
                None,
                crate::agents::ManagedLaunchState::PendingResolution,
            )
        }
    }
}

/// Command-neutral result of attempting one supervised turn.
#[derive(Debug)]
pub enum SupervisedRunOutcome {
    Record(Box<RunRecord>),
    /// The launch's deadline passed after this attempt ended, so no retry started: the record
    /// keeps the attempt's own end, and the launch exits timed out.
    DeadlinePassed(Box<RunRecord>),
    Background {
        agent_name: String,
        run_id: RunId,
        /// Where the settled run will write the captured final response, as a
        /// host path. `None` when no agent launched the run.
        response_path: Option<std::path::PathBuf>,
        /// True when the caller explicitly requested `--report` (`true`) with no agent or booked
        /// fire to receive a report.
        report_without_recipient: bool,
    },
    BudgetExceeded {
        reason: String,
    },
}

impl RunCancellation {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn request(&self) {
        self.requested.store(true, Ordering::SeqCst);
    }

    pub fn reset(&self) {
        self.requested.store(false, Ordering::SeqCst);
    }

    pub fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// Shared flag registered by the CLI's OS signal effect.
    pub fn signal_flag(&self) -> Arc<AtomicBool> {
        self.requested.clone()
    }
}

/// Durably cancel a run and wake its waiter only for the newly-written
/// terminal transition.
pub fn cancel_and_wake(store: &Store, run_id: &RunId) -> Result<RunRecord> {
    let (record, wrote) = cancel(store.paths(), store.runtime_paths(), run_id)?;
    if wrote {
        crate::store::run::wake_run(store.runtime_paths(), &record);
    }
    Ok(record)
}

/// Cancel, recording `reason` when there is one, written with the Canceled status,
/// using only durable paths and the waiter's runtime socket. A run already terminal
/// keeps its record.
pub fn cancel_and_wake_paths(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    reason: Option<CancelReason>,
) -> Result<RunRecord> {
    let (record, wrote) = settle_terminal(paths, runtime, run_id, |record, now| {
        if !record.mark_terminal(RunStatus::Canceled, now) {
            return false;
        }
        record.cancel_reason = reason;
        true
    })?;
    if wrote {
        crate::store::run::wake_run(runtime, &record);
    }
    Ok(record)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunLiveStatus {
    pub agent_status: AgentStatus,
    pub phase: TurnPhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<PaneId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_pct: Option<u8>,
    /// Set while the run is open only because its session is owed a wake or a prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parked_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_review_until: Option<Timestamp>,
}

pub fn create(paths: &StatePaths, record: &RunRecord) -> Result<()> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    crate::store::run::write(&paths.runs_dir, record)
}

pub fn load(paths: &StatePaths, run_id: &RunId) -> Result<RunRecord> {
    crate::store::run::load(&paths.runs_dir, run_id)
}

pub fn list(paths: &StatePaths) -> Result<Vec<RunRecord>> {
    crate::store::run::list(&paths.runs_dir)
}

pub(crate) fn listing(paths: &StatePaths) -> Result<crate::store::run::RunListing> {
    crate::store::run::listing(&paths.runs_dir)
}

/// The records whose status is not terminal, without decoding the terminal
/// ones a listing has already seen.
pub(crate) fn open_listing(paths: &StatePaths) -> Result<Vec<RunRecord>> {
    crate::store::run::open_listing(&paths.runs_dir, &paths.terminal_runs_cache)
}

enum RecordMutation<T> {
    Keep(T),
    Write(T),
}

/// One strand check of a parked run, as the in-pane wrapper sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParkCheck {
    /// Not parked, still owed a wake, or waiting on unapplied hook frames.
    Live,
    /// Nothing owed and no pending hook frame of the run's kind under this
    /// `parked_at`; an identical second check settles.
    Stranded(Timestamp),
    /// This check settled the run: completed a park on a withdrawn message,
    /// raised ask, or compaction continue, or failed any other park.
    Settled,
}

/// Settle only after two nothing-owed checks under the same park timestamp,
/// each seeing no unapplied hook ingress frame of the run's provider kind.
/// A park on a message, raised ask, or compaction continue completes with the
/// parked turn's answer, since the prompt or ask it waited for was withdrawn
/// before opening a turn; any other park, or one an older binary took with no
/// cause, fails as a lost wake.
///
/// A missing runtime card for an open durable row without a deliberate
/// exclusion reason is read through its retained Audit row (`read_owed_wake`),
/// so owed debt still holds the park while an actually empty queue settles.
/// Every successful terminal settle records a `DiagEvent::StrandVerdict`
/// diagnostic with its evidence.
///
/// The CAS protects work resuming between the read and lock: the first
/// in-turn signal (`TurnStarted`, `ToolUsed`, or `AwaitingInput`) clears
/// `parked_at`. Once applied, a wake's turn start precedes its message becoming
/// `Delivered`; a keepalive-opened turn clears the park at its first tool hook
/// instead. While hook drain lags, the acknowledging frames (compaction start,
/// turn start, or tool use) can sit unapplied in the ingress after a `Sent`
/// wake's hold expires, so any unapplied frame of `record.kind` (or an ingress
/// read error) holds the park `Live`.
///
/// A park whose owed read turns into `OwedWake::Answer` (for example after an open raised ask
/// closes without a turn on a `stay: false` schema call) queues the one `ANSWER_OWED` notice here
/// when no notice record exists yet and no ingress frame of `record.kind` is pending.
///
/// The second look covers producer sequences shorter than the check cadence:
/// the digest reporter stamps child `report_message_id` fields and queues the
/// digest in two separate lock holds. When a `Message` or `SoftCompact` park
/// strands on a result-file subagent that still owes its result and has not
/// written the file or received its reminder yet, the second look arms and
/// queues that one reminder instead of completing without a result.
pub fn settle_stranded_park(
    store: &Store,
    record: &RunRecord,
    previous: Option<Timestamp>,
) -> Result<ParkCheck> {
    settle_stranded_park_with_clock(store, record, previous, crate::utils::time::unix_now_ms)
}

fn has_pending_kind_ingress(store: &Store, record: &RunRecord) -> bool {
    match crate::store::ingress::peek_pending(store.paths()) {
        Ok(frames) => frames.iter().any(|frame| frame.source == record.kind),
        Err(error) => {
            tracing::debug!(
                run_id = %record.run_id,
                %error,
                "could not check pending hook ingress for parked run"
            );
            true
        }
    }
}

fn settle_stranded_park_with_clock(
    store: &Store,
    record: &RunRecord,
    previous: Option<Timestamp>,
    diagnostic_clock: impl FnOnce() -> u64,
) -> Result<ParkCheck> {
    let Some(parked_at) = record.parked_at.filter(|_| !record.status.is_terminal()) else {
        return Ok(ParkCheck::Live);
    };
    let Some(agent_id) = record.agent_id.as_ref() else {
        return Ok(ParkCheck::Live);
    };
    let read = match read_owed_wake(store, &record.kind, agent_id, StrandRead::capture) {
        Ok(OwedReading::Owed(OwedWake::Answer)) => {
            if let Some(launch_id) = record.launch_id.as_ref()
                && let Ok(Some(call)) = crate::store::call::load(store.paths(), launch_id)
                && call.owes_answer()
            {
                let needs_notice = match call.asked.as_ref() {
                    None => true,
                    Some(id) => matches!(
                        crate::store::message::read_record(store.paths(), id),
                        Ok(None)
                    ),
                };
                if needs_notice && !has_pending_kind_ingress(store, record) {
                    super::call::requeue_answer_notice(store, &record.run_id);
                }
            }
            return Ok(ParkCheck::Live);
        }
        Ok(OwedReading::Owed(_)) => return Ok(ParkCheck::Live),
        Err(error) => {
            tracing::debug!(run_id = %record.run_id, %error, "could not check parked run wake");
            return Ok(ParkCheck::Live);
        }
        Ok(OwedReading::None(read)) => read,
    };
    if has_pending_kind_ingress(store, record) {
        return Ok(ParkCheck::Live);
    }
    // A reminder park waits on its own notice, which no owed wake counts; an unreadable queue
    // holds it, and a notice never queued (its queue write failed) is queued again by its id.
    if let Some(reminder) = record.pending_result_reminder() {
        let live = match crate::store::message::read_record(store.paths(), reminder) {
            Ok(Some(notice)) => !notice.status.is_terminal(),
            Ok(None) => result_file::requeue_reminder(store, &record.run_id),
            Err(_) => true,
        };
        if live {
            return Ok(ParkCheck::Live);
        }
    }
    if previous != Some(parked_at) {
        return Ok(ParkCheck::Stranded(parked_at));
    }
    // A result-file subagent whose ask or message park closed without a turn still gets its one
    // reminder before completing with no result.
    let reminded = if matches!(
        record.parked_on,
        Some(ParkCause::Message | ParkCause::SoftCompact)
    ) && record.result_file.is_some()
        && owes_result(record)
        && record.result_reminder.is_none()
        && !result_file::written(store.paths(), &record.run_id)
    {
        let (_, updated) = update_record(store.paths(), &record.run_id, |record, now| {
            if record.status.is_terminal()
                || record.parked_at != Some(parked_at)
                || !matches!(
                    record.parked_on,
                    Some(ParkCause::Message | ParkCause::SoftCompact)
                )
                || record.result_reminder.is_some()
                || record
                    .result_file
                    .as_deref()
                    .is_none_or(|path| result_file::read(path).is_some())
            {
                return Ok(RecordMutation::Keep(false));
            }
            Ok(if hold_for_result(record, now).is_some() {
                RecordMutation::Write(true)
            } else {
                RecordMutation::Keep(false)
            })
        })?;
        updated
    } else {
        false
    };
    if reminded {
        let _ = result_file::requeue_reminder(store, &record.run_id);
        return Ok(ParkCheck::Live);
    }
    let mut parked_on = record.parked_on;
    let mut parked_on_ask = record.parked_on_ask;
    let (record, settled) = settle_terminal(
        store.paths(),
        store.runtime_paths(),
        &record.run_id,
        |record, now| {
            if record.parked_at != Some(parked_at) {
                return false;
            }
            parked_on = record.parked_on;
            parked_on_ask = record.parked_on_ask;
            // A withdrawn message, raised ask, or continue leaves the parked turn's answer as
            // the finish.
            if matches!(
                record.parked_on,
                Some(ParkCause::Message | ParkCause::SoftCompact)
            ) {
                return record.mark_terminal(RunStatus::Completed, now);
            }
            if !record.mark_terminal(RunStatus::Failed, now) {
                return false;
            }
            if record.failure_tail.is_none() {
                record.failure_tail = Some(STRANDED_PARK_REASON.to_owned());
            }
            true
        },
    )?;
    if !settled {
        return Ok(ParkCheck::Live);
    }
    crate::store::run::wake_run(store.runtime_paths(), &record);
    let outcome = if record.status == RunStatus::Completed {
        StrandVerdictOutcome::Completed
    } else {
        StrandVerdictOutcome::Failed
    };
    read.emit(
        store.paths(),
        &record,
        agent_id,
        (parked_at, parked_on, parked_on_ask),
        outcome,
        diagnostic_clock(),
    );
    Ok(ParkCheck::Settled)
}

/// Evidence from the wake read, with owner liveness sampled only at emission.
struct StrandRead {
    launch_id: Option<AgentSessionId>,
    pending_waits: Option<usize>,
    owner: Option<RuntimeOwner>,
    dropped_by: Option<StrandDropReason>,
}

impl StrandRead {
    fn capture(
        row: Option<&AgentState>,
        card: Option<&AgentState>,
        dropped_by: Option<RuntimeDropReason>,
    ) -> Self {
        let open = row.filter(|row| row.ended_at.is_none());
        Self {
            launch_id: card.or(row).and_then(|row| row.launch_id.clone()),
            pending_waits: card.map(|card| card.pending_waits.len()),
            owner: open.and_then(|row| row.runtime_owner.clone()),
            dropped_by: open.filter(|_| card.is_none()).map(|_| match dropped_by {
                Some(RuntimeDropReason::Replaced) => StrandDropReason::Replaced,
                Some(RuntimeDropReason::Superseded) => StrandDropReason::Superseded,
                Some(RuntimeDropReason::GhostTtl) => StrandDropReason::GhostTtl,
                None => StrandDropReason::Unknown,
            }),
        }
    }

    fn emit(
        self,
        paths: &StatePaths,
        record: &RunRecord,
        agent_id: &AgentSessionId,
        (parked_at, parked_on, parked_on_ask): (Timestamp, Option<ParkCause>, bool),
        outcome: StrandVerdictOutcome,
        at_ms: u64,
    ) {
        let (owner_pid, owner_process_start, owner_liveness) =
            self.owner.map_or((None, None, None), |owner| {
                let liveness = match owner_liveness(&owner) {
                    ProcessLiveness::Live => StrandOwnerLiveness::Live,
                    ProcessLiveness::Dead => StrandOwnerLiveness::Dead,
                    ProcessLiveness::ForeignNamespace => StrandOwnerLiveness::ForeignNamespace,
                };
                (Some(owner.pid), owner.process_start, Some(liveness))
            });
        let dropped_by = match (self.dropped_by, owner_liveness) {
            (Some(StrandDropReason::Unknown), Some(StrandOwnerLiveness::Dead)) => {
                Some(StrandDropReason::DeadOwner)
            }
            (reason, _) => reason,
        };
        let parked_on = if parked_on_ask {
            Some("ask".to_owned())
        } else {
            parked_on.map(|cause| {
                match cause {
                    ParkCause::Wait => "wait",
                    ParkCause::WakeInFlight => "wake_in_flight",
                    ParkCause::Subagents => "subagents",
                    ParkCause::Team => "team",
                    ParkCause::SoftCompact => "soft_compact",
                    ParkCause::Message => "message",
                }
                .to_owned()
            })
        };
        strand_diag_sink(paths).emit_at_ms(
            DiagEvent::StrandVerdict {
                run_id: record.run_id.clone(),
                agent_kind: record.kind.clone(),
                agent_id: agent_id.clone(),
                launch_id: record.agent_launch_id().cloned().or(self.launch_id),
                parked_at,
                parked_on,
                outcome,
                card_in_snapshot: self.pending_waits.is_some(),
                owner_pid,
                owner_process_start,
                owner_liveness,
                dropped_by,
                pending_waits: self.pending_waits,
            },
            at_ms,
        );
    }
}

fn strand_diag_sink(paths: &StatePaths) -> DiagSink {
    // The resident duty polls the same room; keep its rate limiter across checks.
    static SINK: Mutex<Option<(PathBuf, DiagSink)>> = Mutex::new(None);
    let mut slot = SINK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((root, sink)) = slot.as_ref()
        && root == &paths.root
    {
        return sink.clone();
    }
    let session = crate::workspace::record::read_optional(&paths.workspace_record)
        .ok()
        .flatten()
        .map(|record| record.session_name)
        .unwrap_or_default();
    let sink = DiagSink::under(
        paths.root.clone(),
        paths.workspace_id.clone(),
        session,
        None,
    );
    *slot = Some((paths.root.clone(), sink.clone()));
    sink
}

fn update_record<T>(
    paths: &StatePaths,
    run_id: &RunId,
    update: impl FnOnce(&mut RunRecord, Timestamp) -> Result<RecordMutation<T>>,
) -> Result<(RunRecord, T)> {
    let (record, outcome, newly_terminal) = write_record(paths, run_id, update)?;
    if newly_terminal {
        wake_workflow(paths, &record);
    }
    Ok((record, outcome))
}

/// The open supervised run `agent` serves as the launch of a workflow run's step, while that
/// run still holds the step: the run a relaunch of `agent` carries, so the workflow run takes
/// the relaunch up as its launch. A step the run no longer holds has no launch to carry: the
/// run's sweep stops what is left of it.
pub fn held_step_run<'a>(
    paths: &StatePaths,
    runs: &'a [RunRecord],
    agent: &AgentState,
) -> std::result::Result<Option<&'a RunRecord>, crate::store::workflow_run::WorkflowRunStoreErr> {
    let Some(run) = super::fleet::newest_run(agent, runs).filter(|run| !run.status.is_terminal())
    else {
        return Ok(None);
    };
    let Some(pin) = &run.workflow_step else {
        return Ok(None);
    };
    let record = crate::store::workflow_run::load(&paths.workflow_run(&pin.run))?;
    Ok(record.filter(|record| record.holds(pin)).map(|_| run))
}

/// Wake the script's run whose step `record` was launched for, if any.
///
/// Called after releasing the workspace lock on a newly terminal transition,
/// and by the host exec wrapper once a child exits with an already-terminal run.
pub fn wake_workflow(paths: &StatePaths, record: &RunRecord) {
    if let Some(pin) = &record.workflow_step {
        wake_workflow_run(paths, &pin.run);
    }
}

/// Spawn the pass process of the script's run `id`, detached with fresh null stdio, when the
/// run has not ended: the pass advances it once per change it finds.
pub(crate) fn wake_workflow_run(paths: &StatePaths, id: &crate::ids::WorkflowRunId) {
    let wake = || -> anyhow::Result<()> {
        let Some(run) = crate::store::workflow_run::load(&paths.workflow_run(id))? else {
            return Ok(());
        };
        if run.ended.is_some() && !run.report {
            return Ok(());
        }
        if cfg!(test) {
            return Ok(());
        }
        let root = crate::workspace::record::read(&paths.workspace_record)?.project_root;
        let runtime = RuntimePaths::for_state(paths)?;
        let args = crate::harness::workflow_run::advance_args(&root, id);
        crate::child_process::spawn_detached_reaped(
            crate::proc::rimz_exe(),
            |cmd| {
                crate::child_process::anchor_detached_command(cmd, &runtime).args(&args);
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    cmd.process_group(0);
                }
                Ok(())
            },
            "workflow-advance",
        )?;
        Ok(())
    };
    if let Err(error) = wake() {
        tracing::warn!(%id, %error, "could not wake the workflow run");
    }
}

/// Apply `update` under the workspace lock; once the lock is released, a run that became
/// terminal withdraws the queued messages about it.
fn write_record<T>(
    paths: &StatePaths,
    run_id: &RunId,
    update: impl FnOnce(&mut RunRecord, Timestamp) -> Result<RecordMutation<T>>,
) -> Result<(RunRecord, T, bool)> {
    let written = write_record_locked(paths, run_id, update)?;
    if written.2 {
        withdraw_about_run(paths, &written.0);
    }
    Ok(written)
}

/// Withdraw every open message whose `about_run` names `record`, a run that just ended, while
/// the run still reads terminal under the queue's lock: a run reopened since keeps them. A
/// failure only warns: the write check withdraws them at their write.
fn withdraw_about_run(paths: &StatePaths, record: &RunRecord) {
    let withdraw = || -> std::result::Result<(), Box<dyn std::error::Error>> {
        let about = |message: &crate::store::message::MessageRecord| {
            message.about_run.as_ref() == Some(&record.run_id)
        };
        let Some(store) = Store::open_existing(paths.clone(), RuntimePaths::for_state(paths)?)
        else {
            return Ok(());
        };
        if !store.list_messages()?.iter().any(about) {
            return Ok(());
        }
        let session_name = crate::workspace::record::read(&paths.workspace_record)?.session_name;
        let ended = std::cell::OnceCell::new();
        store.withdraw_messages(&session_name, |message| {
            if !about(message) {
                return None;
            }
            ended
                .get_or_init(|| {
                    load(paths, &record.run_id)
                        .ok()
                        .filter(|run| run.status.is_terminal())
                        .map(|run| format!("child run {} before delivery", run.status.as_str()))
                })
                .clone()
        })?;
        Ok(())
    };
    if let Err(error) = withdraw() {
        tracing::warn!(run_id = %record.run_id, %error, "could not withdraw the ended run's messages");
    }
}

fn write_record_locked<T>(
    paths: &StatePaths,
    run_id: &RunId,
    update: impl FnOnce(&mut RunRecord, Timestamp) -> Result<RecordMutation<T>>,
) -> Result<(RunRecord, T, bool)> {
    let _guard = WorkspaceLock::acquire(&paths.workspace_lock)?;
    let mut record = load(paths, run_id)?;
    let was_terminal = record.status.is_terminal();
    let now = Timestamp::now();
    match update(&mut record, now)? {
        RecordMutation::Keep(outcome) => Ok((record, outcome, false)),
        RecordMutation::Write(outcome) => {
            record.updated_at = now;
            let newly_terminal = !was_terminal && record.status.is_terminal();
            // A result-file run's answer is its file as it stands at this edge, and nothing else.
            let result_file = record.result_file.clone().filter(|_| newly_terminal);
            if let Some(path) = &result_file {
                record.last_message = result_file::read(path);
                // An answer its launcher is not owed reports nothing when this take finds no
                // result; the turn-end fold leaves that to this read.
                if record.last_message.is_none()
                    && record.status == RunStatus::Completed
                    && !owes_result(&record)
                {
                    record.joined_at = Some(now);
                }
            }
            // Waiters read the record unlocked, so a terminal record must imply its file.
            // A no-report plain run is outside the fleet, so this is its only publisher.
            if newly_terminal
                && (record.subagent
                    || record.peer.is_some()
                    || record.team.is_some()
                    || record.report_to == ReportTo::Nobody)
                && let Err(err) = publish_response(paths, &record)
            {
                tracing::warn!(run_id = %record.run_id, error = %err, "publishing subagent response failed");
            }
            crate::store::run::write(&paths.runs_dir, &record)?;
            if let Some(path) = &result_file {
                result_file::remove(path);
            }
            Ok((record, outcome, newly_terminal))
        }
    }
}

pub fn record_pane(paths: &StatePaths, run_id: &RunId, pane_id: PaneId) -> Result<RunRecord> {
    update_record(paths, run_id, |record, _| {
        // A new wrapper in the stamped pane's id is a later generation, not the
        // replaced one, whose own bind came before the stamp.
        let rebound = record.handed_over_from.as_ref() == Some(&pane_id);
        if record.pane_id.as_ref() == Some(&pane_id) && !rebound {
            return Ok(RecordMutation::Keep(()));
        }
        if rebound {
            record.handed_over_from = None;
        }
        record.pane_id = Some(pane_id);
        Ok(RecordMutation::Write(()))
    })
    .map(|(record, ())| record)
}

pub fn record_provider_process(
    paths: &StatePaths,
    run_id: &RunId,
    pid: u32,
    process_start: Option<String>,
) -> Result<RunRecord> {
    update_record(paths, run_id, |record, _| {
        if record.provider_pid == Some(pid)
            && record.provider_process_start.as_ref() == process_start.as_ref()
        {
            return Ok(RecordMutation::Keep(()));
        }
        record.provider_pid = Some(pid);
        record.provider_process_start = process_start;
        Ok(RecordMutation::Write(()))
    })
    .map(|(record, ())| record)
}

/// What the exec wrapper saw when one provider process exited.
#[derive(Clone, Copy, Debug)]
pub struct ProviderExit {
    /// A fresh launch, not a picker, resume, or fork.
    pub fresh_launch: bool,
    pub success: bool,
    pub exit_code: Option<i32>,
    /// The wrapper ended the provider itself, or the launching parent ended.
    pub abrupt: bool,
    /// A stop or interrupt signal reached the wrapper.
    pub signaled: bool,
    /// How many times this wrapper already relaunched its provider.
    pub relaunches: u8,
    /// Spawn to exit of this process.
    pub startup: std::time::Duration,
}

/// What durably says whether a launch's session opened.
#[derive(Clone, Copy, Debug)]
pub enum StartupEvidence {
    /// The launch's run record; `Pending` means RimZ accepted no lifecycle
    /// observation for it.
    Run(RunStatus),
    /// A launch without a run: whether its launch card is still provisional.
    Card { provisional: bool },
}

/// How soon after its spawn a provider must exit for a provisional card, or the
/// wrapper's resume stamp, to count as a startup death. A lazily registering
/// provider keeps that card or stamp until its first prompt, so past this window
/// it says nothing.
pub const CARD_EVIDENCE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// The wrapper's answer to one provider exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupRelaunch {
    /// Not a startup death, or the relaunch is disabled: the exit settles.
    No,
    /// A startup death below the cap: spawn the same command again.
    Due,
    /// A startup death with every allowed relaunch already made.
    Spent,
}

/// Whether a provider exit is a startup death, and whether the wrapper still
/// answers it by spawning the same command again: at most `cap` times per
/// launch, and never at `cap` 0. A `Pending` run is evidence at any startup
/// time: a prompt was handed over and never observed. Neither source proves
/// the provider did nothing: one that acts before its first hook and then
/// exits nonzero may repeat that work. Configuration refusals (exit 78) never relaunch.
pub fn startup_relaunch(exit: ProviderExit, evidence: StartupEvidence, cap: u8) -> StartupRelaunch {
    if exit.exit_code == Some(SESSION_STEP_REFUSED) {
        return StartupRelaunch::No;
    }
    let unopened = match evidence {
        StartupEvidence::Run(status) => status == RunStatus::Pending,
        StartupEvidence::Card { provisional } => {
            provisional && exit.startup <= CARD_EVIDENCE_WINDOW
        }
    };
    let died_at_startup =
        unopened && exit.fresh_launch && !exit.success && !exit.abrupt && !exit.signaled;
    if cap == 0 || !died_at_startup {
        StartupRelaunch::No
    } else if exit.relaunches < cap {
        StartupRelaunch::Due
    } else {
        StartupRelaunch::Spent
    }
}

/// Whether a provider exit warrants startup diagnostics, including pickers, resumes, and forks:
/// an unsuccessful exit within the window that neither the wrapper nor a signal to it caused.
/// Configuration refusals (exit 78) are not provider startup failures.
pub fn provider_startup_exit(exit: ProviderExit) -> bool {
    exit.exit_code != Some(SESSION_STEP_REFUSED)
        && !exit.success
        && !exit.abrupt
        && !exit.signaled
        && exit.startup <= CARD_EVIDENCE_WINDOW
}

/// Store the first non-blank failure tail on a run. A wrapper passes its `pane`,
/// and then a run that pane no longer owns ([`RunRecord::superseded_in`]) is
/// left untouched, as [`fail_if_owned`] leaves it.
pub fn record_failure_tail(
    paths: &StatePaths,
    run_id: &RunId,
    pane: Option<&PaneId>,
    tail: &str,
) -> Result<RunRecord> {
    update_record(paths, run_id, |record, _| {
        if record.failure_tail.is_some() || pane.is_some_and(|pane| record.superseded_in(pane)) {
            return Ok(RecordMutation::Keep(()));
        }
        let Some(tail) = capped_failure_tail(tail) else {
            return Ok(RecordMutation::Keep(()));
        };
        record.failure_tail = Some(tail);
        Ok(RecordMutation::Write(()))
    })
    .map(|(record, ())| record)
}

/// The last `FAILURE_TAIL_CAP` bytes of a failure reason, or nothing for a blank one.
fn capped_failure_tail(tail: &str) -> Option<String> {
    let tail = tail.trim_end();
    (!tail.trim().is_empty()).then(|| {
        crate::proc::tail_output(tail.as_bytes(), FAILURE_TAIL_CAP)
            .trim_end()
            .to_owned()
    })
}

/// The first `FAILURE_TAIL_CAP` bytes of a failure reason, cut on a UTF-8
/// character boundary, or nothing for a blank one.
fn capped_failure_head(reason: &str) -> Option<String> {
    let reason = reason.trim_end();
    if reason.trim().is_empty() {
        return None;
    }
    let mut end = reason.len().min(FAILURE_TAIL_CAP);
    while end > 0 && !reason.is_char_boundary(end) {
        end -= 1;
    }
    let head = reason[..end].trim_end();
    (!head.trim().is_empty()).then(|| head.to_owned())
}

pub(super) fn timeout(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
) -> Result<RunRecord> {
    settle_terminal(paths, runtime, run_id, |record, now| {
        record.mark_terminal(RunStatus::TimedOut, now)
    })
    .map(|(record, _wrote)| record)
}

/// Mark a run timed out only when its durable producer deadline is due.
///
/// The hidden timeout helper rechecks this under the workspace lock so a
/// detached enforcement decision cannot overwrite a run that completed while
/// the helper was starting.
pub fn timeout_if_due(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    now: Timestamp,
    mut harvest: Option<String>,
) -> Result<(RunRecord, bool)> {
    settle_terminal(paths, runtime, run_id, |record, _| {
        if !super::deadline::kill_due(record, now)
            || !record.mark_terminal(RunStatus::TimedOut, now)
        {
            return false;
        }
        if record.last_message.is_none() {
            record.last_message = harvest.take();
        }
        true
    })
}

/// Open the interrupt hold of a subagent turn run from its child's settle
/// marker at `at`, rechecked under the lock as the lifecycle fold checks a
/// hook's interrupt. Returns whether this call opened it.
pub fn hold_interrupted_turn(paths: &StatePaths, run_id: &RunId, at: Timestamp) -> Result<bool> {
    update_record(paths, run_id, |record, _| {
        if !super::deadline::opens_interrupt_hold(record, at) {
            return Ok(RecordMutation::Keep(false));
        }
        record.interrupted_at = Some(at);
        Ok(RecordMutation::Write(true))
    })
    .map(|(_, held)| held)
}

/// Settle a held run canceled once its interrupt window passed with no new
/// turn, with its spend in the terminal write, and wake its waiter. The
/// window and the kill are judged at the locked write, so a run whose kill
/// came due meanwhile is left to the kill. `harvest` fills an absent last
/// message, as the kill's does. Returns the record only when this call settled
/// it.
pub fn expire_interrupt(
    store: &Store,
    run_id: &RunId,
    mut harvest: Option<String>,
) -> Result<Option<RunRecord>> {
    let (record, settled) = settle_terminal(
        store.paths(),
        store.runtime_paths(),
        run_id,
        |record, now| {
            if !super::deadline::interrupt_expired(record, now)
                || !record.mark_terminal(RunStatus::Canceled, now)
            {
                return false;
            }
            if record.last_message.is_none() {
                record.last_message = harvest.take();
            }
            true
        },
    )?;
    if !settled {
        return Ok(None);
    }
    crate::store::run::wake_run(store.runtime_paths(), &record);
    Ok(Some(record))
}

/// Claim the deadline rung due at `now` when `attach` delivers it. `seen` names a result-file
/// run's file as its subagent sees it for the rung's text; it runs on an unlocked read, only when
/// a rung is due, and before the lock is taken.
pub fn claim_rung(
    paths: &StatePaths,
    run_id: &RunId,
    now: Timestamp,
    seen: impl FnOnce(&RunRecord) -> Option<PathBuf>,
    attach: impl FnOnce(&RunRecord, &super::deadline::Rung, Option<&Path>) -> bool,
) -> Result<Option<super::deadline::Rung>> {
    // Records are published atomically, so an unlocked read can rule out the
    // common case (no rung due) without taking the workspace lock on every tool
    // hook; a due rung is re-checked under the lock.
    let unlocked = load(paths, run_id)?;
    if super::deadline::due_rung(&unlocked, now).is_none() {
        return Ok(None);
    }
    let seen = seen(&unlocked);
    update_record(paths, run_id, |record, _| {
        let Some(rung) = super::deadline::due_rung(record, now) else {
            return Ok(RecordMutation::Keep(None));
        };
        if !attach(record, &rung, seen.as_deref()) {
            return Ok(RecordMutation::Keep(None));
        }
        record.deadline_notice_at = Some(rung.at());
        Ok(RecordMutation::Write(Some(rung)))
    })
    .map(|(_, rung)| rung)
}

/// Give back a deadline rung claimed at `claimed` whose send was refused,
/// restoring the `previous` notice stamp the claim replaced, so the rung is
/// due again. A claim that moved on since (a limit hold shifted it) is left
/// alone. Returns whether this call released the rung.
pub fn release_rung(
    paths: &StatePaths,
    run_id: &RunId,
    claimed: Timestamp,
    previous: Option<Timestamp>,
) -> Result<bool> {
    update_record(paths, run_id, |record, _| {
        if record.deadline_notice_at != Some(claimed) {
            return Ok(RecordMutation::Keep(false));
        }
        record.deadline_notice_at = previous;
        Ok(RecordMutation::Write(true))
    })
    .map(|(_, released)| released)
}

/// Claim one provider-limit park of a child run and hold the run through it.
/// The park is named by the child's `last_activity`; a settled run and a park
/// already claimed write nothing. The first claim of a park stores `hold` and
/// moves `deadline_at`, and `deadline_notice_at` when set, later by the held
/// span; a claim again of a stored hold (one an older binary released) moves
/// nothing. A claim for another activity over a stored hold counts its span
/// from that hold's `until` when that is later than its own `since`, so no
/// span is added twice and an earlier refill gives time back. Returns whether
/// this caller made the claim.
pub fn claim_limit_hold(
    paths: &StatePaths,
    run_id: &RunId,
    hold: crate::store::run::LimitHold,
) -> Result<bool> {
    let activity = hold.activity;
    update_record(paths, run_id, |record, _| {
        if record.status.is_terminal()
            || record
                .park_noticed_activity
                .is_some_and(|noticed| noticed >= activity)
        {
            return Ok(RecordMutation::Keep(false));
        }
        record.park_noticed_activity = Some(activity);
        if record
            .limit_hold
            .is_none_or(|stored| stored.activity != activity)
        {
            let unheld_from = record
                .limit_hold
                .map_or(hold.since, |stored| hold.since.max(stored.until));
            let held = hold.until.duration_since(unheld_from);
            record.deadline_at = record.deadline_at.map(|at| at + held);
            record.deadline_notice_at = record.deadline_notice_at.map(|at| at + held);
            record.limit_hold = Some(hold);
        }
        Ok(RecordMutation::Write(true))
    })
    .map(|(_, claimed)| claimed)
}

/// Fail a child run for the provider-limit park named by `activity`, writing
/// `failure` and its sentence in `failure_tail` with the terminal status. A
/// held park fails only once its refill has passed; an unheld one only while
/// no hold claims it. A terminal run is left untouched. Returns the record
/// only when this call wrote it.
pub fn fail_limit_park(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    activity: Timestamp,
    failure: crate::store::run::LimitFailure,
) -> Result<Option<RunRecord>> {
    let (record, wrote) = settle_terminal(paths, runtime, run_id, |record, now| {
        let owed = match record.limit_hold {
            Some(hold) if hold.activity == activity => hold.until <= now,
            _ => record
                .park_noticed_activity
                .is_none_or(|noticed| noticed < activity),
        };
        if !owed || !record.mark_terminal(RunStatus::Failed, now) {
            return false;
        }
        if record.failure_tail.is_none() {
            record.failure_tail = capped_failure_tail(&super::park_notice::failure_tail(&failure));
        }
        record.limit_failure = Some(failure.clone());
        true
    })?;
    Ok(wrote.then_some(record))
}

/// Stamp a nonterminal run as taken from the wrapper in pane `from`, or clear
/// the stamp with `None`. A terminal run is never stamped, but is cleared, so a
/// follow-up turn in the pane a failed restart left keeps owning it. Returns
/// whether the run is nonterminal and now carries `from`.
pub fn hand_over(paths: &StatePaths, run_id: &RunId, from: Option<PaneId>) -> Result<bool> {
    update_record(paths, run_id, |record, _| {
        if from.is_some() && record.status.is_terminal() {
            return Ok(RecordMutation::Keep(false));
        }
        let stamped = from.is_some();
        if record.handed_over_from == from {
            return Ok(RecordMutation::Keep(stamped));
        }
        record.handed_over_from = from;
        Ok(RecordMutation::Write(stamped))
    })
    .map(|(_, stamped)| stamped)
}

/// Claim this run's one silent-child notice. A settled or already-noticed run writes nothing.
pub fn claim_stall_notice(paths: &StatePaths, run_id: &RunId, now: Timestamp) -> Result<bool> {
    update_record(paths, run_id, |record, _| {
        if record.status.is_terminal() || record.stall_noticed_at.is_some() {
            return Ok(RecordMutation::Keep(false));
        }
        record.stall_noticed_at = Some(now);
        Ok(RecordMutation::Write(true))
    })
    .map(|(_, claimed)| claimed)
}

/// Give back only this caller's claim when its notice could not be queued.
pub fn release_stall_notice(paths: &StatePaths, run_id: &RunId, at: Timestamp) -> Result<()> {
    update_record(paths, run_id, |record, _| {
        if record.stall_noticed_at != Some(at) {
            return Ok(RecordMutation::Keep(()));
        }
        record.stall_noticed_at = None;
        Ok(RecordMutation::Write(()))
    })
    .map(|_| ())
}

/// Settle a turn run over its budget, writing the caller's `cost_usd`, the
/// figure the park was judged on, over the cost its spend read finds.
pub fn budget_exceeded(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    cost_usd: Option<f64>,
) -> Result<(RunRecord, bool)> {
    let read = |record: &RunRecord| {
        let spend = read_run_spend(runtime, record);
        RunSpend {
            cost_usd: cost_usd
                .filter(|cost| cost.is_finite() && *cost >= 0.0)
                .or(spend.cost_usd),
            ..spend
        }
    };
    settle_terminal_with(paths, run_id, read, |record, now| {
        record.lifecycle != RunLifecycle::Session
            && record.mark_terminal(RunStatus::BudgetExceeded, now)
    })
}

fn record_spend(
    paths: &StatePaths,
    run_id: &RunId,
    cost_usd: Option<f64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
) -> Result<RunRecord> {
    let cost_usd = cost_usd.filter(|cost| cost.is_finite() && *cost >= 0.0);
    if cost_usd.is_none() && input_tokens.is_none() && output_tokens.is_none() {
        return load(paths, run_id);
    }
    update_record(paths, run_id, |record, _| {
        RunSpend {
            cost_usd,
            input_tokens,
            output_tokens,
        }
        .apply(record);
        Ok(RecordMutation::Write(()))
    })
    .map(|(record, ())| record)
}

pub fn cancel(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
) -> Result<(RunRecord, bool)> {
    settle_terminal(paths, runtime, run_id, |record, now| {
        record.mark_terminal(RunStatus::Canceled, now)
    })
}

/// Fail a non-terminal run and record why in the same locked write, so a
/// waiter released by the terminal record reads the reason with it.
///
/// The reason follows `record_failure_tail`: an existing tail wins and a blank
/// one records nothing. A terminal run is left untouched, reason included.
/// Returns the record only when this call wrote it, for the caller to wake the
/// waiter once the lock has dropped.
pub fn fail_if_nonterminal(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    reason: &str,
) -> Result<Option<RunRecord>> {
    fail_if_owned(paths, runtime, run_id, None, reason)
}

/// [`fail_if_nonterminal`] for the wrapper in `pane`, which leaves a run that
/// pane no longer owns ([`RunRecord::superseded_in`]) untouched. A run held
/// open by an interrupt settles canceled, the outcome its interrupt had.
pub fn fail_if_owned(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    pane: Option<&PaneId>,
    reason: &str,
) -> Result<Option<RunRecord>> {
    fail_owned_with(
        paths,
        runtime,
        run_id,
        pane,
        reason,
        capped_failure_tail,
        WorkflowWake::Send,
    )
}

/// Fail an owned non-terminal run from the in-pane launch step without waking
/// the workflow or the waiter; the host wrapper wakes both once the child exits.
///
/// Leaves runs that `pane` no longer owns ([`RunRecord::superseded_in`]) and
/// runs that are already terminal untouched, keeps any existing `failure_tail`,
/// and caps a newly written reason to its first `FAILURE_TAIL_CAP` bytes on a
/// UTF-8 character boundary.
pub fn fail_step_refusal(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    pane: Option<&PaneId>,
    reason: &str,
) -> Result<Option<RunRecord>> {
    fail_owned_with(
        paths,
        runtime,
        run_id,
        pane,
        reason,
        capped_failure_head,
        WorkflowWake::Defer,
    )
}

fn fail_owned_with(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    pane: Option<&PaneId>,
    reason: &str,
    cap: fn(&str) -> Option<String>,
    wake: WorkflowWake,
) -> Result<Option<RunRecord>> {
    let (record, wrote) = settle_terminal_with_wake(
        paths,
        run_id,
        wake,
        |record| read_run_spend(runtime, record),
        |record, now| {
            let status = if record.interrupted_at.is_some() {
                RunStatus::Canceled
            } else {
                RunStatus::Failed
            };
            if pane.is_some_and(|pane| record.superseded_in(pane))
                || !record.mark_terminal(status, now)
            {
                return false;
            }
            if record.failure_tail.is_none() {
                record.failure_tail = cap(reason);
            }
            true
        },
    )?;
    Ok(wrote.then_some(record))
}

/// Where a completed supervised run stands once one verify command finished.
pub enum VerifyStep {
    /// The run is terminal: canceled, timed out, verified, or out of verify attempts.
    Settled(RunRecord),
    /// The run reopened as `Running`, awaiting the re-prompted turn.
    Reprompt(RunRecord),
}

/// Store one finished verify on a completed run and settle it: a requested
/// cancellation wins, then a check the launch's deadline cut short (timed out),
/// then a pass, then the attempt cap; otherwise the run reopens for a re-prompt.
pub fn settle_verify(
    paths: &StatePaths,
    run_id: &RunId,
    verify: RunVerify,
    cancel_requested: bool,
    deadline_cut: bool,
    max_attempts: u32,
) -> Result<VerifyStep> {
    if cancel_requested || deadline_cut {
        let status = if cancel_requested {
            RunStatus::Canceled
        } else {
            RunStatus::TimedOut
        };
        reopen_for_verify(paths, run_id, verify)?;
        return mark_terminal(paths, run_id, status)
            .map(|(record, _wrote)| VerifyStep::Settled(record));
    }
    if verify.passed {
        return verify_passed(paths, run_id, verify).map(VerifyStep::Settled);
    }
    if verify.attempts == max_attempts {
        return verify_failed(paths, run_id, verify).map(VerifyStep::Settled);
    }
    reopen_for_verify(paths, run_id, verify).map(VerifyStep::Reprompt)
}

fn reopen_for_verify(paths: &StatePaths, run_id: &RunId, verify: RunVerify) -> Result<RunRecord> {
    update_record(paths, run_id, |record, _| {
        require_completed(record)?;
        record.status = RunStatus::Running;
        record.verify = Some(verify);
        record.completed_at = None;
        Ok(RecordMutation::Write(()))
    })
    .map(|(record, ())| record)
}

fn verify_failed(paths: &StatePaths, run_id: &RunId, verify: RunVerify) -> Result<RunRecord> {
    update_record(paths, run_id, |record, now| {
        if record.status == RunStatus::VerifyFailed {
            return Ok(RecordMutation::Keep(()));
        }
        require_completed(record)?;
        record.status = RunStatus::VerifyFailed;
        record.verify = Some(verify);
        record.completed_at = Some(now);
        Ok(RecordMutation::Write(()))
    })
    .map(|(record, ())| record)
}

fn verify_passed(paths: &StatePaths, run_id: &RunId, verify: RunVerify) -> Result<RunRecord> {
    update_record(paths, run_id, |record, _| {
        require_completed(record)?;
        record.verify = Some(verify);
        Ok(RecordMutation::Write(()))
    })
    .map(|(record, ())| record)
}

fn require_completed(record: &RunRecord) -> Result<()> {
    if record.status != RunStatus::Completed {
        return Err(RunStoreErr::InvalidStatus {
            run_id: record.run_id.clone(),
            actual: record.status.as_str(),
            expected: "completed",
        });
    }
    Ok(())
}

/// End a run through `update`, which marks it terminal and returns true, or
/// refuses with false, and write the run's spend in that same locked write.
/// Returns the record and whether this call wrote it.
fn settle_terminal(
    paths: &StatePaths,
    runtime: &RuntimePaths,
    run_id: &RunId,
    update: impl FnMut(&mut RunRecord, Timestamp) -> bool,
) -> Result<(RunRecord, bool)> {
    settle_terminal_with(
        paths,
        run_id,
        |record| read_run_spend(runtime, record),
        update,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkflowWake {
    Send,
    Defer,
}

/// [`settle_terminal`] over the spend read `spend`. The read (a transcript
/// parse) runs off-lock from an unlocked load, and is taken again when the
/// binding it read moved before the lock; a run already terminal at that load
/// costs no read and no write. A peer run's spend is session-cumulative and a
/// team run's is its whole cohort's, which one binding understates, so neither
/// takes a read. The workflow wake follows the write that carries the spend.
fn settle_terminal_with(
    paths: &StatePaths,
    run_id: &RunId,
    spend: impl FnMut(&RunRecord) -> RunSpend,
    update: impl FnMut(&mut RunRecord, Timestamp) -> bool,
) -> Result<(RunRecord, bool)> {
    settle_terminal_with_wake(paths, run_id, WorkflowWake::Send, spend, update)
}

fn settle_terminal_with_wake(
    paths: &StatePaths,
    run_id: &RunId,
    wake: WorkflowWake,
    mut spend: impl FnMut(&RunRecord) -> RunSpend,
    mut update: impl FnMut(&mut RunRecord, Timestamp) -> bool,
) -> Result<(RunRecord, bool)> {
    loop {
        let before = load(paths, run_id)?;
        if before.status.is_terminal() {
            return Ok((before, false));
        }
        let read = if before.peer.is_some() || before.team.is_some() {
            RunSpend::default()
        } else {
            spend(&before)
        };
        let mut rebound = false;
        let (record, wrote, newly_terminal) = write_record(paths, run_id, |record, now| {
            if !same_binding(record, &before) {
                rebound = true;
                return Ok(RecordMutation::Keep(false));
            }
            if !update(record, now) {
                return Ok(RecordMutation::Keep(false));
            }
            read.apply(record);
            Ok(RecordMutation::Write(true))
        })?;
        if newly_terminal && wake == WorkflowWake::Send {
            wake_workflow(paths, &record);
        }
        if !rebound {
            return Ok((record, wrote));
        }
    }
}

/// Whether `record` still names the sessions a spend read of `before` covered.
fn same_binding(record: &RunRecord, before: &RunRecord) -> bool {
    record.agent_id == before.agent_id
        && record.transcript_path == before.transcript_path
        && record.earlier_sessions == before.earlier_sessions
}

fn mark_terminal(
    paths: &StatePaths,
    run_id: &RunId,
    status: RunStatus,
) -> Result<(RunRecord, bool)> {
    update_record(paths, run_id, |record, now| {
        Ok(if record.mark_terminal(status, now) {
            RecordMutation::Write(true)
        } else {
            RecordMutation::Keep(false)
        })
    })
}

/// Fold one lifecycle observation into an optional run record update.
///
/// Returns `Some(record)` only when this observation newly makes the run
/// terminal, so callers can send exactly one wakeup datagram.
/// The caller also owes the workflow wake after settling spend; hook callers
/// should use [`settle_lifecycle`] to perform both.
///
/// The owed callback runs only for a root observation classified Completed,
/// before the writer takes the workspace lock; its lock-free reads must
/// never run inside that lock.
pub fn record_lifecycle(
    paths: &StatePaths,
    run_id: &RunId,
    kind: &str,
    observation: &AgentLifecycleObservation,
    last_message: Option<String>,
    owed: impl FnOnce() -> Option<OwedWake>,
) -> Result<Option<RunRecord>> {
    record_lifecycle_at(
        paths,
        run_id,
        kind,
        observation,
        last_message,
        None,
        None,
        owed,
    )
}

/// [`record_lifecycle`] for an observation the hook ingress stamped at `observed_at`; `None`
/// reads it as observed when the fold runs.
#[expect(
    clippy::too_many_arguments,
    reason = "internal hook-fold entry point taking frame metadata from settle_lifecycle"
)]
fn record_lifecycle_at(
    paths: &StatePaths,
    run_id: &RunId,
    kind: &str,
    observation: &AgentLifecycleObservation,
    last_message: Option<String>,
    turn_error: Option<&crate::agents::AgentTurnError>,
    observed_at: Option<Timestamp>,
    owed: impl FnOnce() -> Option<OwedWake>,
) -> Result<Option<RunRecord>> {
    if observation.parent_agent_id.is_some()
        || matches!(
            observation.signal,
            LifecycleSignal::SubagentStarted | LifecycleSignal::SubagentStopped { .. }
        )
    {
        return Ok(None);
    }
    let completed =
        observation.signal.terminal_disposition() == Some(TerminalDisposition::Completed);
    let owed = if completed { owed() } else { None };
    let result_written = completed && result_file::written(paths, run_id);
    let handed = completed
        .then(|| handed_answer(paths, run_id, observed_at.unwrap_or_else(Timestamp::now)))
        .flatten();
    let (record, transition, _) = write_record(paths, run_id, |record, now| {
        let observed_at = observed_at.unwrap_or(now);
        let fold = fold_lifecycle(
            record,
            kind,
            observation,
            last_message,
            turn_error,
            now,
            observed_at,
            owed,
            result_written,
        );
        if fold != LifecycleFold::Ignored
            && let Some(answer) = &handed
        {
            record.last_message = Some(answer.clone());
        }
        Ok(match fold {
            LifecycleFold::Ignored => RecordMutation::Keep(LifecycleFold::Ignored),
            LifecycleFold::Updated => RecordMutation::Write(LifecycleFold::Updated),
            LifecycleFold::NewlyTerminal => RecordMutation::Write(LifecycleFold::NewlyTerminal),
        })
    })?;
    Ok(matches!(transition, LifecycleFold::NewlyTerminal).then_some(record))
}

/// Settle run `run_id` timed out with `failure`, a call's deadline having stopped its launch:
/// the record when this call settled it, none when it was already terminal.
pub fn time_out_run(store: &Store, run_id: &RunId, failure: &str) -> Result<Option<RunRecord>> {
    let (record, wrote) = update_record(store.paths(), run_id, |record, now| {
        if !record.mark_terminal(RunStatus::TimedOut, now) {
            return Ok(RecordMutation::Keep(false));
        }
        record.failure_tail = Some(failure.to_owned());
        Ok(RecordMutation::Write(true))
    })?;
    if !wrote {
        return Ok(None);
    }
    crate::store::run::wake_run(store.runtime_paths(), &record);
    Ok(Some(record))
}

/// The answer the launch of run `run_id` (its own, a peer's, or a team leader's) handed in
/// during the run's current answer, which ended at `ended_at`, read with no lock held: it stands
/// in for that answer's last message.
fn handed_answer(paths: &StatePaths, run_id: &RunId, ended_at: Timestamp) -> Option<String> {
    let record = load(paths, run_id).ok()?;
    super::call::handed_answer(
        paths,
        record.agent_launch_id()?,
        record.answer_started_at(),
        ended_at,
    )
}

/// Settle provider exit and cumulative spend together for a session run: completed when the
/// registered session exited at rest, failed when it exited mid-turn, before its first turn,
/// or before it registered. An existing terminal status wins; a conversation rebind retries
/// the spend read. The exit of a wrapper in `own_pane` that a restart or molt took the run
/// from ([`RunRecord::superseded_in`]) settles nothing, checked under the lock, so the run
/// waits for the agent's holder session whether the old session exits before or after the
/// replacement binds.
/// The failure-tail callback runs under the workspace lock only for a Pending run,
/// so registration cannot race a failed-run-only pane read.
pub fn settle_session_exit(
    store: &Store,
    run_id: &RunId,
    own_pane: Option<&PaneId>,
    failure_tail: impl FnOnce() -> Option<String>,
) -> Result<Option<RunRecord>> {
    settle_session_exit_with_spend(store, run_id, own_pane, failure_tail, |record| {
        read_run_spend(store.runtime_paths(), record)
    })
}

fn settle_session_exit_with_spend(
    store: &Store,
    run_id: &RunId,
    own_pane: Option<&PaneId>,
    failure_tail: impl FnOnce() -> Option<String>,
    mut spend: impl FnMut(&RunRecord) -> RunSpend,
) -> Result<Option<RunRecord>> {
    let settles = |record: &RunRecord| {
        record.lifecycle == RunLifecycle::Session
            && !record.status.is_terminal()
            && !own_pane.is_some_and(|pane| record.superseded_in(pane))
    };
    let mut failure_tail = Some(failure_tail);
    loop {
        let before = load(store.paths(), run_id)?;
        if !settles(&before) {
            return Ok(None);
        }
        let spend = spend(&before);
        let (record, wrote, _) = write_record(store.paths(), run_id, |record, now| {
            if !settles(record) {
                return Ok(RecordMutation::Keep(false));
            }
            if !same_binding(record, &before) {
                return Ok(RecordMutation::Keep(false));
            }
            let status = if record.status == RunStatus::Pending {
                if record.failure_tail.is_none() {
                    record.failure_tail = failure_tail
                        .take()
                        .and_then(|capture| capture())
                        .and_then(|tail| capped_failure_tail(&tail));
                }
                RunStatus::Failed
            } else if exited_at_rest(store, record, now) {
                RunStatus::Completed
            } else {
                RunStatus::Failed
            };
            spend.apply(record);
            record.mark_terminal(status, now);
            Ok(RecordMutation::Write(true))
        })?;
        if wrote {
            wake_workflow(store.paths(), &record);
            return Ok(Some(record));
        }
        if !settles(&record) {
            return Ok(None);
        }
    }
}

/// Whether a registered session's provider exited at rest, by [`read_exit_rest`]. An
/// unreadable snapshot warns and counts as rest, the settlement this exit had before the reading
/// existed.
fn exited_at_rest(store: &Store, record: &RunRecord, now: Timestamp) -> bool {
    read_exit_rest(store, record, now).unwrap_or_else(|err| {
        tracing::warn!(run_id = %record.run_id, error = %err,
            "could not read the session's rest at exit; settling it completed");
        true
    })
}

/// Whether the agent of the session run `session` exited at rest, read at `now` while the
/// caller holds the workspace lock. It reads the row's turn stamps (a turn was opened) and its
/// rest states ([`rests`](super::idle_stop::rests): no ask, budget park, compaction, busy or
/// parked turn, or background shell), an end stamped since aside. It leaves out the idle rest
/// check's other gates, an owed message or running child and a pending ingress frame, so a
/// session that exits at a clean rest while it owes a message or a child's result ended
/// cleanly. The row read is the agent's holder: a run that still names a session a restart or
/// molt replaced, which the snapshot drops, finds it through the retained rows. A session with no
/// row in either ended at rest, since nothing shows it was not.
fn read_exit_rest(
    store: &Store,
    session: &RunRecord,
    now: Timestamp,
) -> std::result::Result<bool, crate::store::StoreErr> {
    let rests = |agent: &AgentState| {
        agent.turn_started_at.is_some() && super::idle_stop::rests(agent, now).is_ok()
    };
    let Some(id) = session.agent_id.as_ref() else {
        return Ok(true);
    };
    let snapshot = store.snapshot_cached()?;
    if let Some(agent) = crate::address::launch_row(snapshot.agents.iter(), &session.kind, id) {
        return Ok(rests(agent));
    }
    let rows = store.audit_rows()?;
    Ok(crate::address::launch_row(rows.iter(), &session.kind, id).is_none_or(rests))
}

/// Fold a hook lifecycle and settle a newly terminal non-peer run's session spend.
pub fn settle_lifecycle(
    store: &Store,
    run_id: &RunId,
    agent: &AgentDefinition,
    observation: &AgentLifecycleObservation,
    last_message: Option<String>,
    turn_error: Option<&crate::agents::AgentTurnError>,
) -> Result<Option<RunRecord>> {
    let kind = agent.spec().kind;
    let record = record_lifecycle_at(
        store.paths(),
        run_id,
        kind,
        observation,
        last_message,
        turn_error,
        store.hook_ingress_at(),
        || {
            let agent_id = observation.agent_id.as_ref()?;
            match super::owed::owed_wake(store, &agent.spec().kind_id(), agent_id) {
                Ok(owed) => owed,
                Err(err) => {
                    tracing::warn!(error = %err, "could not read wakes owed to supervised run");
                    None
                }
            }
        },
    )?;
    Ok(record.map(|record| settle_spend_and_wake(store, record, Some(agent))))
}

fn settle_spend_and_wake(
    store: &Store,
    record: RunRecord,
    agent: Option<&AgentDefinition>,
) -> RunRecord {
    // Spend is session-cumulative, so it would overstate a later peer turn.
    if record.peer.is_some() {
        wake_workflow(store.paths(), &record);
        return record;
    }
    let spend = read_spend(store.runtime_paths(), &record, agent);
    let record = record_spend(
        store.paths(),
        &record.run_id,
        spend.cost_usd,
        spend.input_tokens,
        spend.output_tokens,
    )
    .unwrap_or_else(|err| {
        tracing::warn!(
            run_id = %record.run_id,
            error = %err,
            "could not record supervised run spend",
        );
        record
    });
    wake_workflow(store.paths(), &record);
    record
}

#[derive(Default)]
struct RunSpend {
    cost_usd: Option<f64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl RunSpend {
    fn apply(self, record: &mut RunRecord) {
        if let Some(cost) = self
            .cost_usd
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
        {
            record.cost_usd = Some(cost);
        }
        if let Some(input) = self.input_tokens {
            record.input_tokens = Some(input);
        }
        if let Some(output) = self.output_tokens {
            record.output_tokens = Some(output);
        }
    }
}

fn read_run_spend(runtime: &RuntimePaths, record: &RunRecord) -> RunSpend {
    let agent = crate::agents::definition_by_kind(record.kind.as_str()).ok();
    read_spend(runtime, record, agent)
}

/// The spend of a run's current binding, and of every earlier one for a
/// session run: each binding's cost from its context sidecar, else from its
/// transcript's priced rows, and its fresh tokens from the transcript.
fn read_spend(
    runtime: &RuntimePaths,
    record: &RunRecord,
    agent: Option<&AgentDefinition>,
) -> RunSpend {
    let prices = crate::agents::pricing::cached_book(&runtime.shared_pricing_table_path());
    let earlier = if record.lifecycle == RunLifecycle::Session && record.team.is_none() {
        record.earlier_sessions.as_slice()
    } else {
        &[]
    };
    let bindings = earlier
        .iter()
        .map(|session| (&session.agent_id, session.transcript_path.as_deref()))
        .chain(
            record
                .agent_id
                .as_ref()
                .map(|id| (id, record.transcript_path.as_deref())),
        );
    let mut spend = RunSpend::default();
    let mut tokens = None::<crate::agents::spending::SessionTokenTotals>;
    for (id, path) in bindings {
        let parsed = agent
            .zip(path)
            .map(|(agent, path)| agent.parse_spend(std::path::Path::new(path), None, &prices));
        let cost = crate::store::agent_context::read_one(runtime, record.kind.as_str(), id)
            .and_then(|context| context.context.cost)
            .and_then(|cost| cost.total_cost_usd)
            .filter(|cost| cost.is_finite() && *cost >= 0.0)
            .or_else(|| {
                crate::agents::spending::session_cost_from_entries(&parsed.as_ref()?.entries, id)?
                    .total_cost_usd
            });
        if let Some(cost) = cost {
            spend.cost_usd = Some(spend.cost_usd.unwrap_or_default() + cost);
        }
        let Some(session) = parsed
            .and_then(|parsed| crate::agents::spending::session_token_totals(&parsed.entries, id))
        else {
            continue;
        };
        let sum = tokens.get_or_insert_default();
        sum.input = sum.input.saturating_add(session.input);
        sum.output = sum.output.saturating_add(session.output);
    }
    spend.input_tokens = tokens.map(|tokens| tokens.input);
    spend.output_tokens = tokens.map(|tokens| tokens.output);
    spend
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LifecycleFold {
    Ignored,
    Updated,
    NewlyTerminal,
}

/// A park that stands in for a complete-then-reopen takes only what the reopen branch writes
/// that the parked turn still needs: a message park's unpark takes the deadline rearm and
/// nothing else (an ask park keeps the run's deadline, distinguished by `parked_on_ask`). A
/// new park cause rules on each reopen write (the rearm, `report_to`, `follow_ups`,
/// `follow_up`, and the cleared `opened_by`, `limit_hold`, and `interrupted_at`).
#[expect(
    clippy::too_many_arguments,
    reason = "pure fold taking the decoded frame's message, turn error, timestamps, and owed wake"
)]
fn fold_lifecycle(
    record: &mut RunRecord,
    kind: &str,
    observation: &AgentLifecycleObservation,
    last_message: Option<String>,
    turn_error: Option<&crate::agents::AgentTurnError>,
    now: Timestamp,
    observed_at: Timestamp,
    owed: Option<OwedWake>,
    result_written: bool,
) -> LifecycleFold {
    let reopen = record.lifecycle == RunLifecycle::Turn
        && record.status.is_terminal()
        && record.subagent
        && matches!(observation.signal, LifecycleSignal::TurnStarted { .. });
    // A team or session run reached this fold by its launch id, which holds across kinds.
    let follows_launch = record.team.is_some() || record.lifecycle == RunLifecycle::Session;
    if (record.kind.as_str() != kind && !follows_launch && record.peer.is_none())
        || (record.status.is_terminal() && !reopen)
        || observation
            .pane_id
            .as_ref()
            .is_some_and(|pane| record.superseded_in(pane))
    {
        return LifecycleFold::Ignored;
    }
    if follows_launch {
        return fold_team_lifecycle(record, kind, observation, last_message);
    }
    // A peer turn reached this fold by its launch id too: it moves onto the holder's session
    // and keeps turn semantics.
    if record.peer.is_some()
        && let Some(observed) = observation.agent_id.as_ref()
    {
        rebind_session(record, kind, observed);
    }
    match (&record.agent_id, &observation.agent_id) {
        (Some(bound), Some(observed)) if observed != bound => return LifecycleFold::Ignored,
        (Some(_), None) => return LifecycleFold::Ignored,
        (None, Some(observed)) => {
            record.agent_id = Some(observed.clone());
            record.agent_name = observation.agent_name.clone().or(record.agent_name.take());
        }
        (None, None) | (Some(_), Some(_)) => {}
    }
    if reopen {
        let started_at = record.answer_started_at();
        record
            .earlier_answers
            .retain(|answer| answer.joined_at.is_none());
        // A no-report answer was owed to nobody; the follow-up is the launcher's.
        if record.joined_at.is_none() && record.report_to == ReportTo::Launcher {
            record.earlier_answers.push(EarlierAnswer {
                ordinal: record.follow_ups + 1,
                status: record.status,
                started_at,
                completed_at: record.completed_at,
                prompt: record
                    .follow_up
                    .as_ref()
                    .and_then(|turn| turn.prompt.clone()),
                failure_tail: record.failure_tail.take(),
                limit_failure: record.limit_failure.take(),
                cancel_reason: record.cancel_reason.take(),
                opened_by: std::mem::take(&mut record.opened_by),
                report_message_id: record.report_message_id.take(),
                joined_at: None,
            });
        }
        rearm_deadline(record, started_at, now);
        record.report_to = ReportTo::Launcher;
        record.follow_ups += 1;
        record.follow_up = Some(FollowUpTurn {
            started_at: now,
            prompt: None,
        });
        record.opened_by.clear();
        record.limit_hold = None;
        record.interrupted_at = None;
        record.status = RunStatus::Running;
        record.completed_at = None;
        record.parked_at = None;
        record.parked_on = None;
        record.parked_on_ask = false;
        record.joined_at = None;
        record.report_message_id = None;
        record.last_message = None;
        record.parked_answer = None;
        record.failure_tail = None;
        record.limit_failure = None;
        record.cancel_reason = None;
        record.result_reminder = None;
    }
    let holds_interrupts = super::deadline::holds_interrupts(record);
    if holds_interrupts
        && record.status == RunStatus::Running
        && matches!(observation.signal, LifecycleSignal::TurnInterrupted { .. })
    {
        return hold_interrupted_turn_open(record, observation, last_message, observed_at);
    }
    if let Some(disposition) = observation.signal.terminal_disposition() {
        // A limit or an overload pauses the turn rather than ending it, so the run of any kind
        // that closes on a turn end waits for a retry, its deadline, process exit, or the user.
        let paused = matches!(
            observation.signal,
            LifecycleSignal::TurnEnded { errored: true, .. }
        ) && turn_error.is_some_and(|error| error.class.pauses_turn());
        // A Stop replayed after the child went back to work belongs to the
        // earlier turn and must not overwrite the live turn's metadata or hold.
        if paused
            && record
                .turn_opened_at
                .is_some_and(|opened| observed_at < opened)
        {
            return LifecycleFold::Ignored;
        }
        if let Some(path) = observation.transcript_path.as_ref() {
            record.transcript_path = Some(path.clone());
        }
        // A pausing end's message that is only its own error text (as some providers send the
        // error as the final message) is no answer, so a retry that ends with no text leaves none.
        let error_text = |message: &str| turn_error.is_some_and(|error| error.is_own_text(message));
        if let Some(message) = last_message.filter(|message| !(paused && error_text(message))) {
            set_turn_message(record, message);
        }
        if paused {
            record.status = RunStatus::Running;
            // Clear prior interrupt/park stamps so expire_interrupt and
            // settle_stranded_park do not settle the paused run.
            record.interrupted_at = None;
            record.parked_at = None;
            record.parked_on = None;
            record.parked_on_ask = false;
            if let Some(reminder) = record.result_reminder.as_mut() {
                reminder.spent = true;
            }
            end_limit_hold(record, observed_at, now);
            return LifecycleFold::Updated;
        }
        if disposition == TerminalDisposition::Completed
            && let Some(owed) = owed
        {
            record.status = RunStatus::Running;
            record.parked_at = Some(now);
            record.parked_on = Some(owed.park_cause());
            record.parked_on_ask = owed == OwedWake::Ask;
            // The turn ended cleanly: the park, not the window, now holds the run.
            record.interrupted_at = None;
            tracing::info!(
                run_id = %record.run_id,
                owed = owed.as_str(),
                "supervised run parked on an owed wake",
            );
            return LifecycleFold::Updated;
        }
        if disposition == TerminalDisposition::Completed
            && record.result_file.is_some()
            && !result_written
            && let Some(fold) = hold_for_result(record, now)
        {
            return fold;
        }
        record.status = match disposition {
            TerminalDisposition::Completed => RunStatus::Completed,
            // A provider exit inside the window keeps the interrupt's outcome,
            // as `fail_if_owned` does.
            TerminalDisposition::Failed
                if record.interrupted_at.is_some()
                    && matches!(observation.signal, LifecycleSignal::Ended) =>
            {
                RunStatus::Canceled
            }
            TerminalDisposition::Failed => RunStatus::Failed,
            TerminalDisposition::Canceled => RunStatus::Canceled,
        };
        record.completed_at = Some(now);
        record.parked_at = None;
        record.parked_on = None;
        record.parked_on_ask = false;
        return LifecycleFold::NewlyTerminal;
    }
    // The first in-turn signal resumes work: a keepalive's turn start is a
    // ping edge the hook never folds. Still fold any first transcript path.
    let in_turn = matches!(
        observation.signal,
        LifecycleSignal::TurnStarted { .. }
            | LifecycleSignal::ToolUsed { .. }
            | LifecycleSignal::AwaitingInput { .. }
    );
    // A hold ends before a message rearm, so its unused span cannot shorten
    // the rearmed deadline.
    let unheld = in_turn && end_limit_hold(record, observed_at, now);
    let spent = in_turn
        && record
            .result_reminder
            .as_mut()
            .is_some_and(|reminder| !std::mem::replace(&mut reminder.spent, true));
    let unparked = record.parked_at.is_some() && in_turn;
    if unparked {
        record.parked_at = None;
        let was_ask_park = std::mem::take(&mut record.parked_on_ask);
        // A message park stands in for the reopen its prompt's turn would
        // otherwise be, so that turn gets the reopen's fresh deadline; an ask
        // park keeps the run's deadline so explicit limits still end it.
        if record.parked_on.take() == Some(ParkCause::Message) && !was_ask_park {
            let started_at = record.answer_started_at();
            rearm_deadline(record, started_at, now);
        }
        // Sealed here, not at park, so a replayed Stop of the parked turn
        // still replaces its own text rather than adding a copy.
        if let Some(answer) = record.last_message.as_ref().filter(|text| !text.is_empty()) {
            record.parked_answer = Some(answer.clone());
        }
    }
    let turn_opened = holds_interrupts
        && matches!(observation.signal, LifecycleSignal::TurnStarted { .. })
        && stamp_turn_start(record, observed_at);
    let first_transcript_path =
        record.transcript_path.is_none() && observation.transcript_path.is_some();
    if !reopen
        && !unparked
        && !unheld
        && !spent
        && !turn_opened
        && record.status != RunStatus::Pending
        && !first_transcript_path
    {
        return LifecycleFold::Ignored;
    }
    record.status = RunStatus::Running;
    if record.transcript_path.is_none() {
        record
            .transcript_path
            .clone_from(&observation.transcript_path);
    }
    LifecycleFold::Updated
}

/// A result-file run's clean turn end with no result, before it settles: the first one its
/// launcher is owed parks on the reminder (`ParkCause::Message`, so the reminded turn gets a
/// fresh deadline), a replay of it changes nothing, and one its launcher is not owed settles,
/// joined by the take in `write_record_locked` when it finds no result, so it reports nothing
/// and earlier answers stay owed. `None` settles.
fn hold_for_result(record: &mut RunRecord, now: Timestamp) -> Option<LifecycleFold> {
    if !owes_result(record) {
        return None;
    }
    match &record.result_reminder {
        None => {
            record.status = RunStatus::Running;
            record.parked_at = Some(now);
            record.parked_on = Some(ParkCause::Message);
            record.parked_on_ask = false;
            record.interrupted_at = None;
            record.result_reminder = Some(crate::store::run::ResultReminder {
                message_id: crate::ids::MessageId::new(),
                spent: false,
            });
            Some(LifecycleFold::Updated)
        }
        Some(reminder) if !reminder.spent && record.parked_at.is_some() => {
            Some(LifecycleFold::Ignored)
        }
        Some(_) => None,
    }
}

/// Whether `record`'s launcher is owed its current answer's result: the launch's own answer, or
/// a follow-up a message opened, never one typed in the pane.
fn owes_result(record: &RunRecord) -> bool {
    record.follow_ups == 0 || !record.opened_by.is_empty()
}

/// Give the turn opening at `now` the run's whole timeout again: `deadline_at`
/// from `timeout`, else the span the old deadline allowed from `started_at`,
/// with any claimed stop rung cleared.
fn rearm_deadline(record: &mut RunRecord, started_at: Timestamp, now: Timestamp) {
    record.deadline_at = record.timeout.map(|timeout| now + timeout).or_else(|| {
        record
            .deadline_at
            .map(|deadline| now + (deadline - started_at))
    });
    record.deadline_notice_at = None;
}

/// Hold an interrupted subagent turn open for a new turn rather than settle it:
/// keep the turn's transcript path and message and stamp the hold at the hook's
/// ingress instant. An interrupt from before the newest turn start, or with a
/// hold already open, changes nothing.
fn hold_interrupted_turn_open(
    record: &mut RunRecord,
    observation: &AgentLifecycleObservation,
    last_message: Option<String>,
    observed_at: Timestamp,
) -> LifecycleFold {
    if !super::deadline::opens_interrupt_hold(record, observed_at) {
        return LifecycleFold::Ignored;
    }
    if let Some(path) = observation.transcript_path.as_ref() {
        record.transcript_path = Some(path.clone());
    }
    if let Some(message) = last_message {
        set_turn_message(record, message);
    }
    record.interrupted_at = Some(observed_at);
    LifecycleFold::Updated
}

/// Stamp a subagent turn run's newest turn start, which later interrupt
/// evidence must postdate, and close an interrupt hold the start comes after.
/// Nothing else moves: the run continues on its own deadline and answer.
/// Returns whether the record changed.
fn stamp_turn_start(record: &mut RunRecord, observed_at: Timestamp) -> bool {
    let mut changed = false;
    if record
        .turn_opened_at
        .is_none_or(|opened| observed_at > opened)
    {
        record.turn_opened_at = Some(observed_at);
        changed = true;
    }
    if record.interrupted_at.is_some_and(|at| observed_at > at) {
        record.interrupted_at = None;
        changed = true;
    }
    changed
}

/// End a provider-limit hold on the child's first in-turn signal or newer
/// errored turn end that pauses (a limit or an overload) observed after the
/// park: a hook received at or before the stop or the activity naming the park
/// is the stopped turn's own, applied late, and keeps the hold. A resume or
/// newer park before the reset gives the unused rest of the held span back to
/// both deadline stamps. Returns whether a hold was ended.
fn end_limit_hold(record: &mut RunRecord, observed_at: Timestamp, now: Timestamp) -> bool {
    let Some(hold) = record
        .limit_hold
        .filter(|hold| observed_at > hold.since.max(hold.activity))
    else {
        return false;
    };
    record.limit_hold = None;
    if now < hold.until {
        let unused = hold.until.duration_since(now);
        record.deadline_at = record.deadline_at.map(|at| at - unused);
        record.deadline_notice_at = record.deadline_notice_at.map(|at| at - unused);
    }
    true
}

/// A team or session run spans every turn of its leader:
/// a turn end keeps the leader's final message and leaves the run open, and
/// the run follows the leader onto a new conversation row of the same launch,
/// since `session_run_id` routed the observation here by launch id.
fn fold_team_lifecycle(
    record: &mut RunRecord,
    kind: &str,
    observation: &AgentLifecycleObservation,
    last_message: Option<String>,
) -> LifecycleFold {
    let Some(observed) = observation.agent_id.as_ref() else {
        return LifecycleFold::Ignored;
    };
    let mut changed = rebind_session(record, kind, observed);
    if let Some(name) = observation.agent_name.clone() {
        record.agent_name = Some(name);
    }
    if let Some(path) = observation.transcript_path.as_ref()
        && record.transcript_path.as_ref() != Some(path)
    {
        record.transcript_path = Some(path.clone());
        changed = true;
    }
    if observation.signal.terminal_disposition().is_some()
        && let Some(message) = last_message.filter(|message| !message.is_empty())
    {
        record.last_message = Some(message);
        changed = true;
    }
    if record.status == RunStatus::Pending {
        record.status = RunStatus::Running;
        changed = true;
    }
    if changed {
        LifecycleFold::Updated
    } else {
        LifecycleFold::Ignored
    }
}

/// Move a team, session, or peer run onto its agent's observed row, whose kind a
/// cross-kind molt may have changed.
fn rebind_session(record: &mut RunRecord, kind: &str, agent_id: &AgentSessionId) -> bool {
    if record.agent_id.as_ref() == Some(agent_id) && record.kind.as_str() == kind {
        return false;
    }
    if record.kind.as_str() != kind {
        record.kind = crate::ids::AgentKind::new_unchecked(kind);
    }
    if record.agent_id.as_ref() == Some(agent_id) {
        return true;
    }
    if record.lifecycle == RunLifecycle::Session && record.team.is_none() {
        if let Some(previous) = record.agent_id.take() {
            record.earlier_sessions.push(RunSession {
                agent_id: previous,
                transcript_path: record.transcript_path.take(),
            });
        }
        record
            .earlier_sessions
            .retain(|session| &session.agent_id != agent_id);
    }
    record.agent_id = Some(agent_id.clone());
    true
}

/// Write one turn's final message after the answer sealed when work resumed.
/// A later message of the same turn replaces only this turn's part, and an
/// empty one adds nothing.
fn set_turn_message(record: &mut RunRecord, message: String) {
    // A result-file run's answer is taken from its file at the terminal write alone.
    if record.result_file.is_some() {
        return;
    }
    record.last_message = Some(match record.parked_answer.as_deref() {
        Some(parked) if message.is_empty() => parked.to_owned(),
        Some(parked) => format!("{parked}\n\n---\n\n{message}"),
        None => message,
    });
}

/// Seed a run's assistant message in tests without ending the run.
#[cfg(any(test, feature = "testkit"))]
pub fn record_assistant_message(
    paths: &StatePaths,
    run_id: &RunId,
    kind: &str,
    agent_id: &AgentSessionId,
    message: String,
) -> Result<()> {
    update_record(paths, run_id, |record, _| {
        let follows_launch = record.team.is_some() || record.lifecycle == RunLifecycle::Session;
        if (record.kind.as_str() != kind && !follows_launch && record.peer.is_none())
            || record.status.is_terminal()
        {
            return Ok(RecordMutation::Keep(()));
        }
        // Team, session, and peer runs follow their agent across conversation rows of one launch.
        if follows_launch || record.peer.is_some() {
            rebind_session(record, kind, agent_id);
        }
        match &record.agent_id {
            Some(bound) if bound != agent_id => return Ok(RecordMutation::Keep(())),
            None => record.agent_id = Some(agent_id.clone()),
            Some(_) => {}
        }
        set_turn_message(record, message);
        Ok(RecordMutation::Write(()))
    })
    .map(|_| ())
}

pub fn live_status(record: &RunRecord, snapshot: &SidebarSnapshot) -> Option<RunLiveStatus> {
    if record.status.is_terminal() {
        return None;
    }
    let agent_id = record.agent_id.as_ref()?;
    let agent = find_agent(&snapshot.agents, &record.kind, agent_id)?;
    Some(RunLiveStatus {
        agent_status: agent.status,
        phase: agent.phase,
        pane_id: agent
            .pane
            .as_ref()
            .map(|pane| pane.pane_id.clone())
            .or_else(|| record.pane_id.clone()),
        context_pct: agent_context_pct(agent),
        parked_at: record.parked_at,
        permission_review_until: agent.permission_review_until(),
    })
}

fn agent_context_pct(agent: &AgentState) -> Option<u8> {
    agent
        .context
        .as_ref()
        .and_then(|context| context.tokens.as_ref())
        // Trust a statusline percentage only alongside its own window; without
        // one, the fold-derived scalar (tied to the resolved window) is the
        // consistent reading.
        .filter(|tokens| tokens.context_window_size.is_some())
        .and_then(|tokens| tokens.used_percentage)
        .or(agent.usage.context_pct)
}

#[cfg(test)]
mod tests;
