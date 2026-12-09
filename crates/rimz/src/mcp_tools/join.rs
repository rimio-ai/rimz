//! `join`: block on one thing the caller started until it ends or the deadline passes, through
//! the poll the command of the same job runs (`rimz agents wait`, `rimz subagents wait`,
//! `rimz teams wait`, `rimz workflow wait`), and answer its result or that it still runs.

use std::path::Path;
use std::time::Duration;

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

/// What `join` answers: `done` with the result, `running` at the deadline, or `ended` for a
/// thing with no record left to read.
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

fn join_inner(
    tools: &Tools,
    args: &JoinArgs,
    cancelled: &dyn Fn() -> bool,
) -> Result<Answer, JoinErr> {
    let (kind, name) = TaskKind::parse(&args.id)?;
    if kind == TaskKind::Ask {
        return Err(refuse_ask());
    }
    let id = args.id.as_str();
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
    let named = owned::resolve(&owners, kind, name, || TaskCatalog::load(Some(&root)))?;
    let mut announcer = WaitCaller::starting_now();
    let session = room.workspace.session_name.clone();
    let store = &room.store;
    let mut interrupt = || {
        if cancelled() {
            return Some(Interrupt::Cancelled);
        }
        announcer.queued(store, &session).map(Interrupt::Queued)
    };
    let joined = match named {
        Named::Gone if kind == TaskKind::Shell => ended_shell(&owners, &root, id, name)?,
        Named::Gone
            if kind == TaskKind::Team
                && owned::ended_team_run(&owners, name)
                    .is_some_and(|run| run.status == RunStatus::TimedOut) =>
        {
            Joined::done(id, None, Some(TEAM_TIMED_OUT.to_owned()))
        }
        Named::Gone => Joined {
            hint: Some(GONE.to_owned()),
            ..Joined::new(id, "ended")
        },
        Named::Schedule { .. } if schedule_disabled(&root, name)? => Joined::new(id, "disabled"),
        Named::Schedule { .. } => Joined {
            report: Some(EACH_FIRE),
            ..Joined::new(id, "running")
        },
        Named::Wait { .. } if kind == TaskKind::Shell => {
            match crate::harness::schedule::wait::ShellJoin::open(&root, name)? {
                Some(mut shell) => {
                    let claims = owners.wakes_caller(shell.target());
                    let will_report = shell_reports_to_caller(claims, shell_on(&root, name));
                    join_shell(id, &mut shell, timeout, claims, will_report, &mut interrupt)?
                }
                None => ended_shell(&owners, &root, id, name)?,
            }
        }
        Named::Wait { .. } => Joined {
            report: Some(BY_MESSAGE),
            ..Joined::new(id, "running")
        },
        Named::Agent { row, live } => join_agent(
            &room,
            &snapshot,
            caller,
            id,
            (row, live, owned::agent_name(owners.rows(), row)),
            timeout,
            (&mut interrupt, cancelled),
        )?,
        Named::Team(cohort) => {
            let checkouts: Vec<_> = cohort
                .members
                .iter()
                .map(|member| member.worktree_path.as_deref())
                .collect();
            let Some(Some(checkout)) = checkouts.first().copied() else {
                return Err(
                    Failure::new(format!("{id} has no checkout to read a board from")).into(),
                );
            };
            if checkouts.iter().any(|other| *other != Some(checkout)) {
                return Err(Failure::new(format!(
                    "{id} has no single checkout to read a board from"
                ))
                .into());
            }
            let worktree = crate::utils::path::normalize_path_lexical(Path::new(checkout));
            let mut targets = [TeamTarget::new(cohort.instance.clone(), worktree.clone())];
            let joined = team_join::join(
                &room.workspace,
                &room.store,
                &crate::config::MachineConfig::load_lenient(),
                &mut targets,
                false,
                Some(timeout),
                &mut interrupt,
                &mut |_| Ok(()),
            )?;
            let will_report = || {
                crate::harness::run::open_team_run_for(room.store.paths(), &cohort.instance)
                    .ok()
                    .flatten()
                    .is_some_and(|run| team_reports_to_caller(Some(&run), &cohort.members, caller))
            };
            match joined {
                team_join::Joined::Finished { status, .. } => {
                    let result = (status == RunStatus::Completed)
                        .then(|| crate::harness::scratch::board_section(&worktree, "Result"))
                        .flatten();
                    // A cohort its call's timeout stopped dissolves short of Done after the
                    // timeout settled its team run.
                    let timed_out = || {
                        owned::ended_team_run(&owners, name)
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
            }
        }
        Named::Workflow { id: run, .. } => {
            join_workflow(&room, caller, id, &run, timeout, &mut interrupt)?
        }
        Named::Ask(_) => return Err(refuse_ask()),
    };
    Ok(Answer::data(&joined))
}

/// Wait on the script run `run` until it ends, a step of it waits on the user, or the join stops.
fn join_workflow(
    room: &Room,
    caller: &AgentState,
    id: &str,
    run: &crate::ids::WorkflowRunId,
    timeout: Duration,
    interrupt: &mut dyn FnMut() -> Option<Interrupt>,
) -> Result<Joined, Failure> {
    use crate::launcher::workflow_wait::{self, RunReading, WaitMode, WaitStop};
    use crate::store::workflow_run::Ending;

    let state = room.store.paths();
    let deadline = std::time::Instant::now().checked_add(timeout);
    let outcome = workflow_wait::wait(
        std::slice::from_ref(run),
        WaitMode::All,
        deadline,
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

/// Join a shell: claim its outcome until the deadline when `claims` (the caller is the agent
/// its message goes to), so its exit comes to this join and not as a message, then read its
/// history once its row is gone. A deadline or an interrupt while the row stands drops the
/// claim; a row gone under the claim (a fire took it, or a cancel) is waited out to the
/// deadline, and a claim found taken at the deadline waits up to `CLAIM_SETTLE` more for the
/// history the taking fire writes next.
fn join_shell(
    id: &str,
    seam: &mut dyn ShellSeam,
    timeout: Duration,
    claims: bool,
    will_report: bool,
    interrupt: &mut dyn FnMut() -> Option<Interrupt>,
) -> anyhow::Result<Joined> {
    let mut deadline = std::time::Instant::now() + timeout;
    let mut present = if claims {
        seam.claim(Some(jiff::Timestamp::now().checked_add(timeout)?))?
    } else {
        seam.present()?
    };
    loop {
        if !present && let Some(record) = seam.ended()? {
            return Ok(shell_outcome(id, &record, claims));
        }
        let why = interrupt();
        let at_deadline = std::time::Instant::now() >= deadline;
        if present && (why.is_some() || at_deadline) {
            if !claims || seam.claim(None)? {
                return Ok(Joined::stopped(id, why, will_report));
            }
            present = false;
            if at_deadline {
                deadline = std::time::Instant::now() + CLAIM_SETTLE;
            }
            continue;
        }
        if !present && matches!(why, Some(Interrupt::Cancelled)) {
            return Ok(Joined::stopped(id, why, false));
        }
        if !present && at_deadline {
            return Ok(Joined {
                hint: Some(GONE.to_owned()),
                ..Joined::new(id, "ended")
            });
        }
        std::thread::sleep(SHELL_POLL);
        if present {
            present = seam.present()?;
        }
    }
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

/// Join a subagent or agent: its supervised run when the run still goes, the agent has ended,
/// or the run is the subagent's or the peer's latest turn or the launch's own, else its live
/// turn, as `rimz agents wait` picks; a settled run is claimed so the digest does not deliver it
/// again.
fn join_agent(
    room: &Room,
    snapshot: &SidebarSnapshot,
    caller: &AgentState,
    id: &str,
    (row, live, name): (&AgentState, Option<&AgentState>, String),
    timeout: Duration,
    (interrupt, cancelled): (&mut dyn FnMut() -> Option<Interrupt>, &dyn Fn() -> bool),
) -> Result<Joined, Failure> {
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
                return Ok(Joined {
                    hint: Some("it ended with no result recorded".to_owned()),
                    ..Joined::new(id, "ended")
                });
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
    let mut waits = WaitSet::new(vec![target], false, Some(timeout));
    let joined = agent_join::join(store, &reader, &mut waits, interrupt, &mut |_| Ok(()))?;
    let answer = match joined {
        agent_join::Joined::Settled { selected, .. } => {
            let Some(outcome) = waits.outcome(selected) else {
                return Err(Failure::new(format!("{id} settled with no outcome")));
            };
            // A cancelled call's answer reaches no one, so the digest keeps the run to deliver.
            // A test holds the call before the claim and after it.
            #[cfg(feature = "testkit")]
            crate::testkit::rendezvous("RIMZ_TEST_MCP_JOIN_CLAIM_GATE");
            if !cancelled() {
                agent_join::mark_joined(store, &room.workspace.session_name, [outcome]);
            }
            #[cfg(feature = "testkit")]
            crate::testkit::rendezvous("RIMZ_TEST_MCP_JOIN_CLAIM_GATE");
            match &outcome.payload {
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
            }
        }
        agent_join::Joined::StillRunning { .. } => Joined::stopped(id, None, will_report),
        agent_join::Joined::Interrupted { answer, .. } => Joined::stopped(id, Some(answer), false),
    };
    Ok(answer)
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
