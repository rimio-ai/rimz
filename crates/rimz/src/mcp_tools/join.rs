//! `join`: block on items the caller started under one shared deadline, through the poll the
//! command of each job runs (`rimz agents wait`, `rimz subagents wait`, `rimz teams wait`,
//! `rimz workflow wait`) and up-front shell claims, answering `{"joined": [...]}` in input order.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::Tools;
use super::owned::{self, GONE, Named, Owners};
use super::room::Room;
use super::start::TaskKind;
use crate::agents::AgentState;
use crate::harness::schedule::catalog::TaskCatalog;
use crate::launcher::agent_join::{self, TerminalPayload, WaitSet, WaitTarget};
use crate::launcher::context::{current_channel, resolve_live_caller};
use crate::launcher::team_join::{self, TeamTarget};
use crate::mcp::catalog::JoinArgs;
use crate::mcp::{Answer, Failure};
use crate::message::announce::{Announcement, WaitCaller};
use crate::store::run::RunStatus;
use crate::store::snapshot::SidebarSnapshot;

const TIMEOUT_DEFAULT: Duration = Duration::from_secs(4 * 60);
/// Under the 600 s server call timeout (`SERVER_CALL_TIMEOUT_SECS`) RimZ registers on
/// Antigravity, Codex, and Pi.
const TIMEOUT_MAX: Duration = Duration::from_secs(9 * 60);
/// How a wait's outcome reaches the caller.
const BY_MESSAGE: &str = "its outcome comes to you as a message; join does not wait for it";
/// What a booker hears of a schedule's fires: each one's outcome, as a message.
const EACH_FIRE: &str = "a message comes after each fire; join does not wait for it";
/// At a join deadline when a message to the caller is certain however the item ends.
const WILL_REPORT: &str = "a message will reach you when it ends; you can keep working or end \
     your turn instead of joining again";
/// At a join deadline when no message is guaranteed to reach the caller on every outcome.
const NO_REPORT: &str =
    "no message is guaranteed to reach you when it ends; check `tasks` or `join` again later";
/// A shell's outcome a fire sent before the join's claim landed.
const ALSO_SENT: &str = "this outcome also came to you as a message";
/// A shell canceled before its command exited.
const CANCELED: &str = "it was canceled before its command exited";
/// The detail of a team its call's `timeout` stopped.
const TEAM_TIMED_OUT: &str =
    "timed_out: its timeout stopped the team before its board reached Done";
/// How often a shell join reads the shell's row, and its history once the row is gone.
const SHELL_POLL: Duration = Duration::from_millis(100);
/// How long past its deadline a join waits for history when dropping its claim finds a fire
/// took it: that fire writes the history just after it removes the row.
const CLAIM_SETTLE: Duration = Duration::from_secs(10);

const _: () = {
    assert!(TIMEOUT_DEFAULT.as_secs() <= TIMEOUT_MAX.as_secs());
    assert!(
        TIMEOUT_MAX.as_secs() + CLAIM_SETTLE.as_secs()
            < crate::mcp::catalog::SERVER_CALL_TIMEOUT_SECS as u64
    );
};

#[derive(Serialize)]
struct JoinAnswer {
    joined: Vec<Joined>,
}

#[derive(Default, Serialize)]
struct Joined {
    id: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
}

impl Joined {
    fn new(id: &str, status: &'static str) -> Self {
        Self {
            id: id.to_owned(),
            status,
            ..Self::default()
        }
    }

    fn done(id: &str, result: Option<String>, detail: Option<String>) -> Self {
        Self {
            result,
            detail,
            ..Self::new(id, "done")
        }
    }

    /// Still running when the join stopped early: at the deadline, on the call's cancel, or on a
    /// message queued for the caller.
    fn stopped(id: &str, why: Option<Interrupt>, will_report: bool) -> Self {
        let hint = match why {
            Some(Interrupt::Queued(announcement)) => Some(announcement.to_string()),
            Some(Interrupt::Cancelled) => None,
            None => Some(if will_report { WILL_REPORT } else { NO_REPORT }.to_owned()),
        };
        Self {
            hint,
            ..Self::new(id, "running")
        }
    }
}

/// Why a join stopped before its deadline.
#[derive(Clone)]
enum Interrupt {
    Cancelled,
    Queued(Announcement),
}

enum JoinErr {
    Ask(Failure),
    Other(Failure),
}

impl From<Failure> for JoinErr {
    fn from(failure: Failure) -> Self {
        Self::Other(failure)
    }
}

impl From<anyhow::Error> for JoinErr {
    fn from(err: anyhow::Error) -> Self {
        Self::Other(Failure::from(err))
    }
}

fn refuse_ask() -> JoinErr {
    JoinErr::Ask(Failure::new("cannot join an ask").with_hint(
        "end your turn to wait for the user's reply, which arrives as your next prompt; \
         use `stop` with this id to withdraw the ask",
    ))
}

pub(super) fn join(
    tools: &Tools,
    args: &JoinArgs,
    cancelled: &dyn Fn() -> bool,
) -> Result<Answer, Failure> {
    join_inner(tools, args, cancelled).map_err(|err| match err {
        JoinErr::Ask(failure) => failure,
        JoinErr::Other(failure) => failure.append_hint(crate::mcp::catalog::JOIN_WAIT_REMINDER),
    })
}

fn dedupe_ids(ids: &[String]) -> Vec<&str> {
    let mut unique = Vec::with_capacity(ids.len());
    let mut seen = HashSet::with_capacity(ids.len());
    for id in ids {
        if seen.insert(id.as_str()) {
            unique.push(id.as_str());
        }
    }
    unique
}

fn combine_id_failures(total_ids: usize, mut failures: Vec<(&str, JoinErr)>) -> JoinErr {
    if total_ids == 1
        && failures.len() == 1
        && let Some((_, err)) = failures.pop()
    {
        return err;
    }
    let all_asks = failures
        .iter()
        .all(|(_, err)| matches!(err, JoinErr::Ask(_)));
    let mut errors = Vec::with_capacity(failures.len());
    let mut hints = Vec::new();
    let mut seen_hints = HashSet::new();
    for (id, err) in failures {
        let failure = match err {
            JoinErr::Ask(failure) | JoinErr::Other(failure) => failure,
        };
        if failure.error.contains(id) {
            errors.push(failure.error);
        } else {
            errors.push(format!("{id}: {}", failure.error));
        }
        if let Some(hint) = failure.hint
            && seen_hints.insert(hint.clone())
        {
            hints.push(hint);
        }
    }
    let mut combined = Failure::new(errors.join("; "));
    if !hints.is_empty() {
        combined = combined.with_hint(hints.join("; "));
    }
    if all_asks {
        JoinErr::Ask(combined)
    } else {
        JoinErr::Other(combined)
    }
}

fn join_inner(
    tools: &Tools,
    args: &JoinArgs,
    cancelled: &dyn Fn() -> bool,
) -> Result<Answer, JoinErr> {
    let mut announcer = WaitCaller::starting_now();
    let ids = dedupe_ids(&args.ids);
    let parsed: Vec<_> = ids
        .iter()
        .map(|&id| {
            let entry = match TaskKind::parse(id) {
                Ok((TaskKind::Ask, _)) => Err(refuse_ask()),
                Ok(pair) => Ok(pair),
                Err(failure) => Err(JoinErr::Other(failure)),
            };
            (id, entry)
        })
        .collect();
    if parsed.iter().all(|(_, entry)| entry.is_err()) {
        let failures = parsed
            .into_iter()
            .filter_map(|(id, entry)| entry.err().map(|err| (id, err)))
            .collect();
        return Err(combine_id_failures(ids.len(), failures));
    }
    let timeout = match args.timeout.as_deref() {
        None => TIMEOUT_DEFAULT,
        Some(raw) => crate::utils::time::parse_compact_duration(raw)
            .map_err(|err| Failure::new(format!("invalid timeout `{raw}`: {err}")))?
            .min(TIMEOUT_MAX),
    };
    let room = Room::open(&tools.start_dir)?;
    let snapshot = room.alive_snapshot()?;
    let caller = resolve_live_caller(&room.store, &snapshot)?;
    let audit = room.store.audit_rows().map_err(anyhow::Error::from)?;
    let owners = Owners::new(caller, &snapshot.agents, &audit, room.store.paths());
    let root = room.workspace.project_root.clone();
    let settled_runs: RefCell<Vec<(WaitSet, usize)>> = RefCell::new(Vec::new());
    let mut steps: Vec<(&str, Step<'_, crate::harness::schedule::wait::ShellJoin>)> =
        Vec::with_capacity(parsed.len());
    let mut failures: Vec<(&str, JoinErr)> = Vec::new();
    for (id, entry) in parsed {
        let (kind, name) = match entry {
            Ok(pair) => pair,
            Err(err) => {
                failures.push((id, err));
                continue;
            }
        };
        let named = match owned::resolve(&owners, kind, name, || TaskCatalog::load(Some(&root))) {
            Ok(named) => named,
            Err(failure) => {
                failures.push((id, failure.into()));
                continue;
            }
        };
        let step = match named {
            Named::Gone if kind == TaskKind::Shell => match ended_shell(&owners, &root, id, name) {
                Ok(joined) => Step::Ready(joined),
                Err(failure) => {
                    failures.push((id, failure.into()));
                    continue;
                }
            },
            Named::Gone
                if kind == TaskKind::Team
                    && owned::ended_team_run(&owners, name)
                        .is_some_and(|run| run.status == RunStatus::TimedOut) =>
            {
                Step::Ready(Joined::done(id, None, Some(TEAM_TIMED_OUT.to_owned())))
            }
            Named::Gone => Step::Ready(Joined {
                hint: Some(GONE.to_owned()),
                ..Joined::new(id, "ended")
            }),
            Named::Schedule { .. } if schedule_disabled(&root, name)? => {
                Step::Ready(Joined::new(id, "disabled"))
            }
            Named::Schedule { .. } => Step::Ready(Joined {
                report: Some(EACH_FIRE),
                ..Joined::new(id, "running")
            }),
            Named::Wait { .. } if kind == TaskKind::Shell => {
                match crate::harness::schedule::wait::ShellJoin::open(&root, name)? {
                    Some(shell) => {
                        let claims = owners.wakes_caller(shell.target());
                        let will_report = shell_reports_to_caller(claims, shell_on(&root, name));
                        Step::Shell(ClaimedShell::new(shell, claims, will_report))
                    }
                    None => match ended_shell(&owners, &root, id, name) {
                        Ok(joined) => Step::Ready(joined),
                        Err(failure) => {
                            failures.push((id, failure.into()));
                            continue;
                        }
                    },
                }
            }
            Named::Wait { .. } => Step::Ready(Joined {
                report: Some(BY_MESSAGE),
                ..Joined::new(id, "running")
            }),
            Named::Agent { row, live } => {
                let agent_name = owned::agent_name(owners.rows(), row);
                match select_agent_target(&room, &snapshot, caller, id, (row, live, agent_name)) {
                    Ok(AgentJoinPlan::Ready(joined)) => Step::Ready(joined),
                    Ok(AgentJoinPlan::Wait {
                        target,
                        reader,
                        will_report,
                    }) => {
                        let store_ref = &room.store;
                        let settled_ref = &settled_runs;
                        Step::Wait(Box::new(move |deadline, interrupt| {
                            let remaining = deadline.saturating_duration_since(Instant::now());
                            let (joined, settled) = wait_agent_target(
                                store_ref,
                                &reader,
                                id,
                                target,
                                will_report,
                                remaining,
                                interrupt,
                            )?;
                            if let Some(settled) = settled {
                                settled_ref.borrow_mut().push(settled);
                            }
                            Ok(joined)
                        }))
                    }
                    Err(failure) => {
                        failures.push((id, failure.into()));
                        continue;
                    }
                }
            }
            Named::Team(cohort) => {
                let checkouts: Vec<_> = cohort
                    .members
                    .iter()
                    .map(|member| member.worktree_path.as_deref())
                    .collect();
                let Some(Some(checkout)) = checkouts.first().copied() else {
                    failures.push((
                        id,
                        Failure::new(format!("{id} has no checkout to read a board from")).into(),
                    ));
                    continue;
                };
                if checkouts.iter().any(|other| *other != Some(checkout)) {
                    failures.push((
                        id,
                        Failure::new(format!("{id} has no single checkout to read a board from"))
                            .into(),
                    ));
                    continue;
                }
                let plan = TeamJoinPlan {
                    id,
                    name,
                    cohort,
                    worktree: crate::utils::path::normalize_path_lexical(Path::new(checkout)),
                };
                let room_ref = &room;
                let owners_ref = &owners;
                Step::Wait(Box::new(move |deadline, interrupt| {
                    join_team(room_ref, owners_ref, plan, deadline, interrupt)
                }))
            }
            Named::Workflow { id: run, .. } => {
                let room_ref = &room;
                Step::Wait(Box::new(move |deadline, interrupt| {
                    join_workflow(room_ref, caller, id, &run, deadline, interrupt)
                }))
            }
            Named::Ask(_) => {
                failures.push((id, refuse_ask()));
                continue;
            }
        };
        steps.push((id, step));
    }
    if !failures.is_empty() {
        return Err(combine_id_failures(ids.len(), failures));
    }
    #[cfg(feature = "testkit")]
    crate::testkit::rendezvous("RIMZ_TEST_MCP_JOIN_AFTER_TARGET_READS");
    let session = room.workspace.session_name.clone();
    let store = &room.store;
    let run = execute_steps(steps, timeout, CLAIM_SETTLE, cancelled, || {
        announcer.queued(store, &session)
    });
    let settled_runs = settled_runs.into_inner();
    let gate = run.outcome.is_ok() && !settled_runs.is_empty();
    if gate {
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_MCP_JOIN_CLAIM_GATE");
    }
    let joined = finish_steps(
        run,
        cancelled,
        || {
            if !settled_runs.is_empty() {
                let outcomes: Vec<_> = settled_runs
                    .iter()
                    .filter_map(|(waits, selected)| waits.outcome(*selected))
                    .collect();
                agent_join::mark_joined(store, &session, outcomes);
            }
        },
        |id, record| deliver_claimed_shell(&room, caller, id, record),
    );
    if gate {
        #[cfg(feature = "testkit")]
        crate::testkit::rendezvous("RIMZ_TEST_MCP_JOIN_CLAIM_GATE");
    }
    Ok(Answer::data(&JoinAnswer { joined: joined? }))
}

struct TeamJoinPlan<'a> {
    id: &'a str,
    name: &'a str,
    cohort: crate::address::TeamCohort<'a>,
    worktree: PathBuf,
}

fn join_team(
    room: &Room,
    owners: &Owners<'_>,
    plan: TeamJoinPlan<'_>,
    deadline: Instant,
    interrupt: &mut dyn FnMut() -> Option<Interrupt>,
) -> Result<Joined, Failure> {
    let TeamJoinPlan {
        id,
        name,
        cohort,
        worktree,
    } = plan;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let mut targets = [TeamTarget::new(cohort.instance.clone(), worktree.clone())];
    let joined = team_join::join(
        &room.workspace,
        &room.store,
        &crate::config::MachineConfig::load_lenient(),
        &mut targets,
        false,
        Some(remaining),
        interrupt,
        &mut |_| Ok(()),
    )?;
    let will_report = || {
        crate::harness::run::open_team_run_for(room.store.paths(), &cohort.instance)
            .ok()
            .flatten()
            .is_some_and(|run| team_reports_to_caller(Some(&run), &cohort.members, owners.caller))
    };
    Ok(match joined {
        team_join::Joined::Finished { status, .. } => {
            let result = (status == RunStatus::Completed)
                .then(|| crate::harness::scratch::board_section(&worktree, "Result"))
                .flatten();
            let timed_out = || {
                owned::ended_team_run(owners, name)
                    .is_some_and(|run| run.status == RunStatus::TimedOut)
            };
            let detail = match status {
                RunStatus::Completed => None,
                _ if timed_out() => Some(TEAM_TIMED_OUT.to_owned()),
                _ => Some("the cohort ended before its board reached Done".to_owned()),
            };
            Joined::done(id, result, detail)
        }
        team_join::Joined::Interrupted(why) => Joined::stopped(id, Some(why), false),
        team_join::Joined::StillRunning => Joined::stopped(id, None, will_report()),
    })
}

/// Wait on the script run `run` until it ends, a step of it waits on the user, or the join stops.
fn join_workflow(
    room: &Room,
    caller: &AgentState,
    id: &str,
    run: &crate::ids::WorkflowRunId,
    deadline: Instant,
    interrupt: &mut dyn FnMut() -> Option<Interrupt>,
) -> Result<Joined, Failure> {
    use crate::launcher::workflow_wait::{self, RunReading, WaitMode, WaitStop};
    use crate::store::workflow_run::Ending;

    let state = room.store.paths();
    let outcome = workflow_wait::wait(
        std::slice::from_ref(run),
        WaitMode::All,
        Some(deadline),
        |run| -> Result<RunReading, Failure> {
            let record = crate::store::workflow_run::load(&state.workflow_run(run))
                .map_err(anyhow::Error::from)?
                .ok_or_else(|| Failure::new(format!("{id} has no record left to read")))?;
            Ok(workflow_wait::read(Some(&room.store), record))
        },
        interrupt,
    )?;
    match outcome.stop {
        WaitStop::Ended { .. } => {
            let record = outcome
                .readings
                .into_iter()
                .next()
                .map(RunReading::into_record)
                .ok_or_else(|| Failure::new(format!("{id} has no record left to read")))?;
            match record.ended.as_ref().map(|ended| &ended.ending) {
                Some(Ending::Done { result }) => {
                    Ok(Joined::done(id, Some(result.to_string()), None))
                }
                Some(Ending::Failed { reason, .. }) => {
                    Ok(Joined::done(id, None, Some(format!("failed: {reason}"))))
                }
                Some(Ending::Canceled) => Ok(Joined::done(id, None, Some("canceled".to_owned()))),
                None => Err(Failure::new(format!("{id} has no record left to read"))),
            }
        }
        WaitStop::Asking { step, .. } => Ok(Joined {
            hint: Some(format!(
                "step {step} of the run waits on the user; call `tasks` with `full: true` to \
                 read the open steps, or tell the user `rimz workflow show {run}`"
            )),
            ..Joined::new(id, "running")
        }),
        WaitStop::Interrupted(interrupt) => Ok(Joined::stopped(id, Some(interrupt), false)),
        WaitStop::TimedOut => {
            let will_report = outcome
                .readings
                .first()
                .is_some_and(|reading| workflow_reports_to_caller(reading.record(), caller));
            Ok(Joined::stopped(id, None, will_report))
        }
    }
}

/// What a shell join reads and writes of a shell, apart from the store.
trait ShellSeam {
    /// Claim the shell's outcome until `until`, or drop the claim; `false` once its row is gone.
    fn claim(&mut self, until: Option<jiff::Timestamp>) -> anyhow::Result<bool>;
    /// Whether the shell's row is still there.
    fn present(&mut self) -> anyhow::Result<bool>;
    /// The shell's terminal history record, once one is written.
    fn ended(&mut self)
    -> anyhow::Result<Option<crate::harness::schedule::run_log::LoopRunRecord>>;
}

impl ShellSeam for crate::harness::schedule::wait::ShellJoin {
    fn claim(&mut self, until: Option<jiff::Timestamp>) -> anyhow::Result<bool> {
        crate::harness::schedule::wait::ShellJoin::claim(self, until)
    }

    fn present(&mut self) -> anyhow::Result<bool> {
        Ok(crate::harness::schedule::wait::ShellJoin::present(self))
    }

    fn ended(
        &mut self,
    ) -> anyhow::Result<Option<crate::harness::schedule::run_log::LoopRunRecord>> {
        Ok(crate::harness::schedule::wait::ShellJoin::ended(self))
    }
}

struct ClaimedShell<S: ShellSeam> {
    seam: S,
    claims: bool,
    will_report: bool,
    claimed_by_call: bool,
    present: bool,
    claim_held: bool,
    settled: bool,
    consumed: Option<Box<crate::harness::schedule::run_log::LoopRunRecord>>,
}

impl<S: ShellSeam> ClaimedShell<S> {
    fn new(seam: S, claims: bool, will_report: bool) -> Self {
        Self {
            seam,
            claims,
            will_report,
            claimed_by_call: false,
            present: false,
            claim_held: false,
            settled: false,
            consumed: None,
        }
    }

    fn arm(&mut self, claim_until: jiff::Timestamp) -> anyhow::Result<()> {
        if self.claims {
            self.present = self.seam.claim(Some(claim_until))?;
            self.claimed_by_call = self.present;
            self.claim_held = self.present;
        }
        Ok(())
    }

    fn wait(
        &mut self,
        id: &str,
        shared_deadline: Instant,
        settle_deadline: Instant,
        settle: Duration,
        interrupt: &mut dyn FnMut() -> Option<Interrupt>,
    ) -> anyhow::Result<Joined> {
        if !self.claims || self.present {
            self.present = self.seam.present()?;
            if !self.present {
                self.claim_held = false;
            }
        }
        let mut deadline = shared_deadline;
        loop {
            if !self.present
                && let Some(record) = self.seam.ended()?
            {
                self.settled = true;
                let joined = shell_outcome(id, &record, self.claims);
                if self.claimed_by_call
                    && record.result == crate::harness::schedule::run_log::LoopRunResult::Joined
                {
                    self.consumed = Some(Box::new(record));
                }
                return Ok(joined);
            }
            let why = interrupt();
            let at_deadline = Instant::now() >= deadline;
            if self.present && (why.is_some() || at_deadline) {
                if !self.claims {
                    return Ok(Joined::stopped(id, why, self.will_report));
                }
                let dropped = self.seam.claim(None)?;
                self.claim_held = false;
                if dropped {
                    return Ok(Joined::stopped(id, why, self.will_report));
                }
                self.present = false;
                deadline = settle_deadline.min(Instant::now() + settle);
                continue;
            }
            if !self.present && matches!(why, Some(Interrupt::Cancelled)) {
                return Ok(Joined::stopped(id, why, false));
            }
            if !self.present && at_deadline {
                return Ok(Joined {
                    hint: Some(GONE.to_owned()),
                    ..Joined::new(id, "ended")
                });
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(SHELL_POLL.min(remaining));
            if self.present {
                self.present = self.seam.present()?;
                if !self.present {
                    self.claim_held = false;
                }
            }
        }
    }

    fn take_undelivered(
        &mut self,
        settle_deadline: Instant,
        settle: Duration,
    ) -> Option<crate::harness::schedule::run_log::LoopRunRecord> {
        if let Some(record) = self.consumed.take() {
            return Some(*record);
        }
        if !self.claimed_by_call || self.settled {
            return None;
        }
        if self.claim_held {
            self.claim_held = false;
            match self.seam.claim(None) {
                Ok(true) => return None,
                Ok(false) => self.present = false,
                Err(_) => return None,
            }
        } else if self.present {
            return None;
        }
        let deadline = settle_deadline.min(Instant::now() + settle);
        loop {
            match self.seam.ended() {
                Ok(Some(record)) => {
                    self.settled = true;
                    return (record.result
                        == crate::harness::schedule::run_log::LoopRunResult::Joined)
                        .then_some(record);
                }
                Ok(None) => {}
                Err(_) => return None,
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            std::thread::sleep(SHELL_POLL.min(remaining));
        }
    }
}

impl<S: ShellSeam> Drop for ClaimedShell<S> {
    fn drop(&mut self) {
        if self.claim_held {
            let _ = self.seam.claim(None);
            self.claim_held = false;
        }
    }
}

type WaitClosure<'a> =
    Box<dyn FnOnce(Instant, &mut dyn FnMut() -> Option<Interrupt>) -> Result<Joined, Failure> + 'a>;

enum Step<'a, S: ShellSeam> {
    Ready(Joined),
    Shell(ClaimedShell<S>),
    Wait(WaitClosure<'a>),
}

struct StepRun<S: ShellSeam> {
    outcome: Result<Vec<Joined>, Failure>,
    shells: Vec<(String, ClaimedShell<S>)>,
    settle_deadline: Instant,
    settle: Duration,
}

fn execute_steps<S: ShellSeam>(
    mut steps: Vec<(&str, Step<'_, S>)>,
    timeout: Duration,
    settle: Duration,
    cancelled: &dyn Fn() -> bool,
    mut queued: impl FnMut() -> Option<Announcement>,
) -> StepRun<S> {
    let deadline = Instant::now() + timeout;
    let settle_deadline = deadline + settle;
    let armed = jiff::Timestamp::now()
        .checked_add(timeout)
        .map_err(anyhow::Error::from)
        .and_then(|claim_until| {
            steps.iter_mut().try_for_each(|(_, step)| match step {
                Step::Shell(shell) => shell.arm(claim_until),
                Step::Ready(_) | Step::Wait(_) => Ok(()),
            })
        });
    let mut shells = Vec::new();
    let mut rest = steps.into_iter();
    let outcome = armed.map_err(Failure::from).and_then(|()| {
        let mut latched: Option<Interrupt> = None;
        let mut interrupt = || -> Option<Interrupt> {
            if cancelled() {
                latched = Some(Interrupt::Cancelled);
                return latched.clone();
            }
            if latched.is_none() {
                latched = queued().map(Interrupt::Queued);
            }
            latched.clone()
        };
        let mut results = Vec::with_capacity(rest.len());
        for (id, step) in rest.by_ref() {
            results.push(match step {
                Step::Ready(joined) => joined,
                Step::Shell(mut shell) => {
                    let joined = shell.wait(id, deadline, settle_deadline, settle, &mut interrupt);
                    shells.push((id.to_owned(), shell));
                    joined?
                }
                Step::Wait(wait) => wait(deadline, &mut interrupt)?,
            });
        }
        Ok(results)
    });
    shells.extend(rest.filter_map(|(id, step)| match step {
        Step::Shell(shell) => Some((id.to_owned(), shell)),
        Step::Ready(_) | Step::Wait(_) => None,
    }));
    StepRun {
        outcome,
        shells,
        settle_deadline,
        settle,
    }
}

fn finish_steps<S: ShellSeam>(
    run: StepRun<S>,
    cancelled: &dyn Fn() -> bool,
    mark_settled: impl FnOnce(),
    mut deliver_shell: impl FnMut(&str, &crate::harness::schedule::run_log::LoopRunRecord),
) -> Result<Vec<Joined>, Failure> {
    if run.outcome.is_ok() && !cancelled() {
        mark_settled();
        return run.outcome;
    }
    for (id, mut shell) in run.shells {
        if let Some(record) = shell.take_undelivered(run.settle_deadline, run.settle) {
            deliver_shell(&id, &record);
        }
    }
    run.outcome
}

/// A shell whose row is gone: its last outcome from history, for a caller that armed it, else
/// `ended`.
fn ended_shell(owners: &Owners, root: &Path, id: &str, name: &str) -> Result<Joined, Failure> {
    let Some((record, target)) =
        crate::harness::schedule::wait::ShellJoin::last_outcome(root, name)
            .and_then(|record| record.wakes.clone().map(|target| (record, target)))
    else {
        return Ok(Joined {
            hint: Some(GONE.to_owned()),
            ..Joined::new(id, "ended")
        });
    };
    if !owners.armed_self_wait(&target) {
        return Err(owned::refused(id));
    }
    Ok(shell_outcome(id, &record, owners.wakes_caller(&target)))
}

fn shell_facts(
    record: &crate::harness::schedule::run_log::LoopRunRecord,
) -> (String, Option<PathBuf>) {
    let verdict = record
        .watch
        .as_ref()
        .map_or_else(|| record.result.label().to_owned(), |watch| watch.label());
    let output = record
        .check
        .as_ref()
        .and_then(|check| check.output_path.clone());
    let detail = match &output {
        Some(path) => {
            let size = crate::disk::summary::FileSummary::measure(path)
                .ok()
                .filter(|summary| !summary.is_empty())
                .map_or_else(|| "no output".to_owned(), |summary| summary.label());
            format!("{verdict} · {size}")
        }
        None => verdict,
    };
    (detail, output)
}

fn claimed_shell_message(
    id: &str,
    record: &crate::harness::schedule::run_log::LoopRunRecord,
) -> String {
    let (detail, output) = shell_facts(record);
    match output {
        Some(path) => format!(
            "{id} finished ({detail}) while a `join` claimed it, and the `join` ended without \
             answering.\nOutput: {}",
            path.display()
        ),
        None => format!(
            "{id} finished ({detail}) while a `join` claimed it, and the `join` ended without \
             answering."
        ),
    }
}

fn deliver_claimed_shell(
    room: &Room,
    caller: &AgentState,
    id: &str,
    record: &crate::harness::schedule::run_log::LoopRunRecord,
) {
    let audit = room.store.audit_rows().ok();
    let current = audit
        .as_ref()
        .and_then(|rows| crate::address::launch_row(rows.iter(), &caller.kind, caller.launch_key()))
        .unwrap_or(caller);
    if current.session_over() {
        return;
    }
    let (target, mode) = if current.agent_id.is_provisional() {
        let Some(name) = current.name.as_deref() else {
            return;
        };
        let handle = match crate::address::lane_label(current) {
            Some(lane) => format!("@{name}#{lane}"),
            None => format!("@{name}"),
        };
        (
            handle,
            crate::message::dispatch::DispatchMode::Boundary {
                gate: crate::store::message::DeliveryGate::Done,
                not_before: None,
                after: Vec::new(),
                when: Vec::new(),
            },
        )
    } else {
        (
            format!("@{}", current.agent_id),
            crate::message::dispatch::DispatchMode::Steer,
        )
    };
    let request = crate::message::dispatch::DispatchRequest {
        target,
        text: claimed_shell_message(id, record),
        target_scope: None,
        current_channel: current_channel(&room.workspace, Some(&room.store)).address_context(),
        caller: None,
        sender: crate::store::message::MessageSender::Harness {
            notice: crate::store::message::HarnessNotice::Wait,
        },
        automated: true,
        allow_fanout: false,
        mux: None,
        force: false,
        auto_compact: None,
        mode,
        resuming_recipient: None,
        reply_wanted: false,
        premises: crate::store::message::Premise::NONE,
        about_run: None,
        selected: Vec::new(),
    };
    if let Err(err) = crate::message::dispatch::dispatch(&room.workspace, &room.store, request) {
        tracing::warn!(
            id,
            error = %err,
            "delivering claimed shell outcome after join ended without answering"
        );
    }
}

/// A shell's outcome from its history: the exit or verdict, the output file and its size, and,
/// for the agent the shell's message goes to (`own`), whether a message carried it too; or
/// `ended` for a shell canceled first.
fn shell_outcome(
    id: &str,
    record: &crate::harness::schedule::run_log::LoopRunRecord,
    own: bool,
) -> Joined {
    use crate::harness::schedule::run_log::LoopRunResult;
    if record.result == LoopRunResult::Canceled {
        return Joined {
            hint: Some(CANCELED.to_owned()),
            ..Joined::new(id, "ended")
        };
    }
    let (detail, output) = shell_facts(record);
    Joined {
        hint: (own && record.result == LoopRunResult::Delivered).then(|| ALSO_SENT.to_owned()),
        ..Joined::done(
            id,
            output.map(|path| path.display().to_string()),
            Some(detail),
        )
    }
}

/// Whether schedule `name` is switched off, so no fire and no message comes while it stays so.
fn schedule_disabled(root: &Path, name: &str) -> anyhow::Result<bool> {
    use crate::harness::schedule::arming::ArmState;
    let catalog = TaskCatalog::load(Some(root))?;
    let Some(task) = catalog.visible().get(name) else {
        return Ok(false);
    };
    let records = crate::harness::schedule::task_record::load()?;
    let arming = records
        .live(&task.key_for_root(name, root))
        .and_then(|(_, record)| record.arming.as_ref());
    Ok(matches!(
        ArmState::resolve(arming, task.source(), jiff::Timestamp::now()),
        ArmState::Disabled(_)
    ))
}

/// Whether `run` is the self-cleaning run `row`'s own launch opened (a `stay: false` call's,
/// say), which no later turn of that launch supersedes, so its record is the answer while the
/// pane closes. A kept run's agent works on, and its later turns supersede the run.
fn own_run(run: &crate::store::run::RunRecord, row: &AgentState) -> bool {
    run.self_cleanup
        && run.peer.is_none()
        && run.team.is_none()
        && run.launch_id.is_some()
        && run.launch_id == row.launch_id
}

enum AgentJoinPlan {
    Ready(Joined),
    Wait {
        target: WaitTarget,
        reader: crate::address::AddressContext,
        will_report: bool,
    },
}

fn select_agent_target(
    room: &Room,
    snapshot: &SidebarSnapshot,
    caller: &AgentState,
    id: &str,
    (row, live, name): (&AgentState, Option<&AgentState>, String),
) -> Result<AgentJoinPlan, Failure> {
    let store = &room.store;
    let run = crate::launcher::stop::newest_run_for_agent(store, row)?;
    let latest_turn = |run: &crate::store::run::RunRecord| -> Result<bool, Failure> {
        let Some(peer) = live.filter(|_| run.peer.is_some()) else {
            return Ok(false);
        };
        let view =
            crate::message::turn_wait::TurnWaitView::load(store).map_err(anyhow::Error::from)?;
        Ok(crate::harness::run::describes_latest_turn(
            run,
            peer,
            view.completion(peer),
        ))
    };
    let reader = current_channel(&room.workspace, Some(store)).address_context();
    let (target, will_report) = match run {
        Some(run)
            if !run.status.is_terminal()
                || live.is_none()
                || (run.subagent && row.is_launched_child())
                || own_run(&run, row)
                || latest_turn(&run)? =>
        {
            let reports = agent_reports_to_caller(Some(&run), row, caller);
            (
                WaitTarget::Run {
                    run_id: run.run_id,
                    name,
                    typed_reference: id.to_owned(),
                    reason: None,
                },
                reports,
            )
        }
        _ => {
            let Some(live) = live else {
                return Ok(AgentJoinPlan::Ready(Joined {
                    hint: Some("it ended with no result recorded".to_owned()),
                    ..Joined::new(id, "ended")
                }));
            };
            (
                WaitTarget::Agent {
                    reference: crate::address::instance_address(live, snapshot, &reader),
                    typed_reference: id.to_owned(),
                    name,
                    reason: None,
                    kind: live.kind.clone(),
                    completed_seen_at: None,
                },
                false,
            )
        }
    };
    Ok(AgentJoinPlan::Wait {
        target,
        reader,
        will_report,
    })
}

fn wait_agent_target(
    store: &crate::Store,
    reader: &crate::address::AddressContext,
    id: &str,
    target: WaitTarget,
    will_report: bool,
    timeout: Duration,
    interrupt: &mut dyn FnMut() -> Option<Interrupt>,
) -> Result<(Joined, Option<(WaitSet, usize)>), Failure> {
    let mut waits = WaitSet::new(vec![target], false, Some(timeout));
    let joined = agent_join::join(store, reader, &mut waits, interrupt, &mut |_| Ok(()))?;
    match joined {
        agent_join::Joined::Settled { selected, .. } => {
            let Some(outcome) = waits.outcome(selected) else {
                return Err(Failure::new(format!("{id} settled with no outcome")));
            };
            let answer = match &outcome.payload {
                TerminalPayload::Run(record) => {
                    let detail = (record.status != RunStatus::Completed).then(|| {
                        let status = record.status.as_str();
                        record
                            .failure_tail
                            .as_deref()
                            .map_or_else(|| status.to_owned(), |tail| format!("{status}: {tail}"))
                    });
                    Joined::done(id, record.last_message.clone(), detail)
                }
                TerminalPayload::Agent {
                    completion,
                    last_message,
                    ..
                } => {
                    let detail = (*completion == crate::agents::TurnCompletion::Failed)
                        .then(|| "its turn failed".to_owned());
                    Joined::done(id, last_message.clone(), detail)
                }
                TerminalPayload::Disappeared => Joined {
                    hint: Some("it left the room while the join waited".to_owned()),
                    ..Joined::new(id, "ended")
                },
            };
            Ok((answer, Some((waits, selected))))
        }
        agent_join::Joined::StillRunning { .. } => {
            Ok((Joined::stopped(id, None, will_report), None))
        }
        agent_join::Joined::Interrupted { answer, .. } => {
            Ok((Joined::stopped(id, Some(answer), false), None))
        }
    }
}

/// Whether joining `row`'s open run guarantees a message to `caller` however it ends.
fn agent_reports_to_caller(
    run: Option<&crate::store::run::RunRecord>,
    row: &AgentState,
    caller: &AgentState,
) -> bool {
    run.is_some_and(|run| crate::harness::fleet::run_reports_to_caller(run, row, caller))
}

/// Whether joining a team's open run guarantees a message to `caller` however it ends.
fn team_reports_to_caller(
    run: Option<&crate::store::run::RunRecord>,
    members: &[&AgentState],
    caller: &AgentState,
) -> bool {
    let Some(run) = run else {
        return false;
    };
    let Some(team) = &run.team else {
        return false;
    };
    let Some(leader) =
        crate::address::launch_row(members.iter().copied(), &run.kind, &team.launch_id)
    else {
        return false;
    };
    crate::harness::fleet::run_reports_to_caller(run, leader, caller)
}

/// Whether a workflow run's record still owes a message to `caller` however the run ends.
fn workflow_reports_to_caller(
    record: &crate::store::workflow_run::Record,
    caller: &AgentState,
) -> bool {
    use crate::config::CheckOn;
    use crate::store::workflow_run::Starter;
    if !record.report || !record.starter.owed() {
        return false;
    }
    match &record.starter {
        Starter::Hand => false,
        Starter::Agent { .. } => record.starter.is_agent(caller),
        Starter::Task { booked_by, on, .. } => {
            matches!(on, Some(CheckOn::Any) | None)
                && booked_by.first().is_some_and(|to| {
                    caller.launch_id.as_ref() == Some(&to.agent_id)
                        || (caller.kind == to.kind && caller.answers_to(&to.agent_id))
                })
        }
    }
}

/// Read the shell entry's `on` filter from the room's catalog; `None` if unreadable or absent.
fn shell_on(root: &Path, name: &str) -> Option<Option<crate::config::CheckOn>> {
    TaskCatalog::load(Some(root))
        .ok()
        .and_then(|catalog| catalog.visible().get(name).map(|task| task.entry().on))
}

/// Whether a shell's outcome is certain to reach the caller as a message after the join drops its
/// claim at the deadline: it must wake the caller, its catalog entry must be readable, and `on`
/// must keep every outcome.
fn shell_reports_to_caller(claims: bool, on: Option<Option<crate::config::CheckOn>>) -> bool {
    claims && matches!(on, Some(Some(crate::config::CheckOn::Any) | None))
}

#[cfg(test)]
mod tests;
