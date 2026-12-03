//! The loop task verdict: whether a task needs you, why, in what words, and what blocks
//! a waiting condition. `rimz loop list`, `loop watch`, and the sidebar decide through
//! this one body. Read-only: it belongs to the sidebar import graph, takes the room's
//! paths from its caller, appends no record, runs no migration, and claims no run or watch
//! lock; its lock probes take only the directory gate the clock pass's probes take.

use std::collections::BTreeMap;
use std::path::Path;

use jiff::{Timestamp, ZonedDateTime};
use serde::Serialize;

use crate::config::TaskEntry;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::harness::when::{self, CiSource, Verdict, WhenExpr, WindowReadings};
use crate::ids::{HoldKind, TaskId};
use crate::store::workflow_run::{OpenStep, Record, StepAgents, Work, waits_on_user};
use crate::theme::fmt::{age_label, checkout_name, one_line};

use super::arming::{ArmState, DisabledReason};
use super::catalog::{LoadedTask, TaskCatalog};
use super::run_log::{LoopRunStats, RunPolarity};
use super::task_record::{self, FireMark, TaskRecords};
use super::{
    ParsedTrigger, TaskActionKind, TaskKind, TaskTiming, TaskTimingState, Trigger, fire, run_lock,
    signal, strikes,
};

#[cfg(test)]
mod tests;

/// Why a task needs you. The order is the order `loop list` prints its hints in; the
/// serde names are the `--json` `attention` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    CheckoutGone,
    Strikes,
    Failing,
    PrClosed,
    NoForge,
    Held,
    Blocked,
    Invalid,
    Parked,
    Lost,
}

/// One start of the task the room holds: an open step's room hold.
pub struct Hold<'a> {
    pub since: Timestamp,
    pub kind: Option<HoldKind>,
    pub reason: &'a str,
}

impl<'a> Hold<'a> {
    /// The room hold `step` waits in, if it waits in one.
    pub fn of_step(step: &'a OpenStep) -> Option<Self> {
        let Work::Held {
            since,
            hold: crate::store::workflow_run::Hold::Room { reason, kind },
        } = &step.work
        else {
            return None;
        };
        Some(Self {
            since: *since,
            kind: *kind,
            reason,
        })
    }
}

/// Whether a fire of task `task` started `run`.
pub fn started_by(run: &Record, task: &TaskId) -> bool {
    run.starter.fire().is_some_and(|fire| fire.task() == *task)
}

/// Every fact the verdict reads for one row.
pub struct Facts<'a> {
    pub holds: Vec<Hold<'a>>,
    /// `None` for a held run lock no catalog row claims.
    pub task: Option<TaskFacts<'a>>,
}

pub struct TaskFacts<'a> {
    pub task: &'a LoadedTask,
    pub timing: Option<&'a TaskTiming>,
    /// The stored checkout (`dir`), when the row names one.
    pub checkout: Option<&'a Path>,
    /// The task has fired, by [`fired`]: a gone checkout then means it is finished.
    pub fired: bool,
    /// The task has a run in progress, by [`run_in_progress`].
    pub in_progress: bool,
    /// Switched off, for any reason.
    pub disabled: bool,
    /// The acting fire since the row was armed failed.
    pub last_failed: bool,
    pub exit: Option<&'a str>,
    pub strikes: u32,
    /// Whether the watch row's watcher is missing past grace with no recorded terminal verdict.
    pub watcher_lost: bool,
    /// The reader is the delivery's target.
    pub you: bool,
}

/// The cause that needs you and its reason, by priority: a hold that needs a fix, an
/// unfired task's gone checkout, a blocked project, an invalid row, strikes, failing, a
/// waiting one-off's pull request closed without merging, a live condition key whose
/// checkout has no supported forge, a lost watcher.
pub fn decide(facts: &Facts<'_>) -> Option<(Attention, String)> {
    if let Some(hold) = facts
        .holds
        .iter()
        .filter(|hold| hold.kind.is_some_and(|kind| kind.needs_fix()))
        .min_by_key(|hold| hold.since)
    {
        return Some((Attention::Held, hold.reason.to_owned()));
    }
    let row = facts.task.as_ref()?;
    let task = row.task;
    if !row.fired
        && let Some(dir) = row.checkout
        && !dir.is_dir()
    {
        return Some((
            Attention::CheckoutGone,
            format!("checkout {} is gone", checkout_name(dir)),
        ));
    }
    if let Some(state) = task.source().blocked_state() {
        return Some((
            Attention::Blocked,
            format!("blocked · project {}", state.as_str()),
        ));
    }
    if let Err(error) = task.trigger() {
        return Some((Attention::Invalid, format!("invalid: {error}")));
    }
    if let Err(error) = task.action() {
        return Some((Attention::Invalid, format!("invalid: {error}")));
    }
    if let Some(timing) = row.timing
        && let ArmState::Disabled(DisabledReason::Strikes(strikes)) = timing.arm_state()
    {
        return Some((
            Attention::Strikes,
            format!("disabled after {strikes} strikes"),
        ));
    }
    if !row.in_progress && !row.disabled && row.last_failed {
        let strikes = strikes::threshold(task.entry())
            .map(|max| format!(" · {}/{max} strikes", row.strikes))
            .unwrap_or_default();
        let exit = row
            .exit
            .map(|exit| format!(" · exit {exit}"))
            .unwrap_or_default();
        return Some((Attention::Failing, format!("✗ failing{strikes}{exit}")));
    }
    if let Some(key) = closed_pr(row) {
        return Some((Attention::PrClosed, format!("{key} closed without merging")));
    }
    if let Some(key) = no_forge(row) {
        let reason = when::condition::unread_reason(Some(when::UnreadReason::NoForge), None);
        return Some((Attention::NoForge, format!("{key}: {reason}")));
    }
    if row.watcher_lost {
        let wake = task
            .entry()
            .wait
            .as_ref()
            .map(|target| {
                format!(
                    " · will not wake {}",
                    TaskActionKind::Deliver.text(&target.handle, Some(task.entry()), row.you)
                )
            })
            .unwrap_or_default();
        return Some((Attention::Lost, format!("watcher gone{wake}")));
    }
    None
}

/// The key of the closed pull request an unfired one-off waits on, when the condition
/// cannot hold without that pull request merging.
fn closed_pr(row: &TaskFacts<'_>) -> Option<String> {
    if row.fired || row.task.kind() == TaskKind::Routine {
        return None;
    }
    let timing = row.timing?;
    let Ok(ParsedTrigger {
        trigger: Trigger::Condition { expr, .. },
        ..
    }) = timing.parsed()
    else {
        return None;
    };
    let TaskTimingState::Waiting { readings, .. } = timing.state() else {
        return None;
    };
    expr.closed_pr_term(&readings).map(|term| term.key.clone())
}

/// The condition key a live, unfired task cannot read because its checkout has no
/// supported forge. A closed room reads no forge, so it never names one.
fn no_forge(row: &TaskFacts<'_>) -> Option<String> {
    if row.fired || row.disabled {
        return None;
    }
    let timing = row.timing?;
    if timing.arm_state() != ArmState::Live {
        return None;
    }
    timing.no_forge_key().map(ToOwned::to_owned)
}

/// Whether a run waiting on the user takes the row over: it replaces only a lost watcher.
pub fn parked_overrides(current: Option<Attention>) -> bool {
    current.is_none_or(|attention| attention == Attention::Lost)
}

/// `<name> <step> <word>[: <text>]` and its age, kept apart so only the text clips.
pub fn run_summary(
    name: &str,
    step: &str,
    word: &str,
    text: Option<&str>,
    since: Timestamp,
    now: Timestamp,
) -> (String, String) {
    let text = text
        .map(|text| format!(": {}", one_line(text)))
        .unwrap_or_default();
    (
        format!("{name} {step} {word}{text}"),
        age_label(now.duration_since(since).as_secs().max(0) as u64),
    )
}

/// The first waiting run's summary and how many more runs wait on the user, as its text and its
/// age tail; the row's reason is the two joined by a space.
pub fn parked_words(first: (String, String), more: usize) -> (String, String) {
    let (text, age) = first;
    let tail = if more > 0 {
        format!("{age} (+{more} more)")
    } else {
        age
    };
    (format!("{} run(s) waiting on you: {text}", more + 1), tail)
}

/// Whether a run record falls at or after the row's wait was armed.
pub fn since_wait_armed(entry: Option<&TaskEntry>, at: Timestamp) -> bool {
    entry
        .and_then(|entry| entry.wait_meta.as_ref())
        .is_none_or(|meta| at >= meta.armed_at)
}

/// Whether a one-off has launched into its checkout: the rule that puts it under DONE.
pub fn fired(task: &LoadedTask, launch: Option<&FireMark>) -> bool {
    task.kind() == TaskKind::OneOff && launch.is_some()
}

/// The open steps of task `task`'s live runs that the room holds, by the checkout of each run;
/// none for a task with no record.
pub fn capacity_waits<'a>(
    runs: &'a [Record],
    task: Option<&'a TaskId>,
) -> impl Iterator<Item = (&'a Path, &'a Record, &'a OpenStep)> + 'a {
    runs.iter()
        .filter(move |run| run.ended.is_none() && task.is_some_and(|task| started_by(run, task)))
        .flat_map(|run| {
            run.open
                .values()
                .filter(|step| Hold::of_step(step).is_some())
                .map(move |step| (run.checkout.as_path(), run, step))
        })
}

/// A task's run in progress, by [`run_in_progress`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InProgress<H> {
    /// The run lock is held; `H` is what the caller read of its holder.
    Locked(H),
    /// No run lock is held, and a live workflow run of the task is in progress.
    Run {
        /// When the run was created: the start a display that reads it running counts from.
        since: Timestamp,
        /// No open step of the run is held: it is executing, not holding.
        executing: bool,
    },
}

impl<H> InProgress<H> {
    /// Whether the run reads as running: the lock is held, or the run executes.
    pub fn executing(&self) -> bool {
        match self {
            Self::Locked(_) => true,
            Self::Run { executing, .. } => *executing,
        }
    }
}

/// Whether task `task` has a run in progress: its held run lock, as the caller read it, or else a
/// live workflow run of the task (none for a task with no record), since a fire's run outlives
/// its runner and the lock. With an acting result since the row was armed (recorded at
/// `acting_at`), only a run created after it counts: a run's report stamps its record at the
/// run's end, so a run created at or before that instant (an `each_worktree` sibling) is not in
/// progress. With none (a first fire, a history of skips or refusals), every live run counts. Of
/// several, the earliest-created executing run, else the earliest held one.
pub fn run_in_progress<H>(
    lock: Option<H>,
    runs: &[Record],
    task: Option<&TaskId>,
    acting_at: Option<Timestamp>,
) -> Option<InProgress<H>> {
    if let Some(holder) = lock {
        return Some(InProgress::Locked(holder));
    }
    runs.iter()
        .filter(|run| {
            task.is_some_and(|task| started_by(run, task))
                && run.ended.is_none()
                && acting_at.is_none_or(|at| run.created_at > at)
        })
        .map(|run| {
            let held = run
                .open
                .values()
                .any(|step| matches!(step.work, Work::Held { .. }));
            (!held, run.created_at)
        })
        .min_by_key(|(executing, since)| (!executing, *since))
        .map(|(executing, since)| InProgress::Run { since, executing })
}

/// A room's condition readings, read once and shared by each task's observation.
pub struct RoomReadings<'a> {
    source: Option<CiSource>,
    windows: WindowReadings<'a>,
    states: BTreeMap<String, when::WhenState>,
    stamps: BTreeMap<String, Timestamp>,
    records: TaskRecords,
}

/// A task's runtime stamp (`loop-fire.json`, `loop-when.json`) as the planner reads it: under the
/// task id of the live record bound to `key` (a [`super::task_record::Binding::key`]), else under
/// its name, what an older RimZ, or this one before the task was bound, wrote.
pub fn stamp<'a, T>(
    stamps: &'a BTreeMap<String, T>,
    records: &TaskRecords,
    key: &str,
    name: &str,
) -> Option<&'a T> {
    records
        .live(key)
        .and_then(|(id, _)| stamps.get(id.as_str()))
        .or_else(|| stamps.get(name))
}

impl<'a> RoomReadings<'a> {
    /// Forge readings come only from an open room's sidebar; `open` says whether one runs.
    pub fn new(runtime: Option<&'a RuntimePaths>, open: bool, now: Timestamp) -> Self {
        Self {
            source: runtime.filter(|_| open).map(CiSource::read),
            windows: WindowReadings::new(runtime, now),
            states: runtime.map(fire::last_when_states).unwrap_or_default(),
            stamps: runtime.map(fire::last_stamps).unwrap_or_default(),
            records: task_record::load().unwrap_or_default(),
        }
    }

    /// Task `name`'s condition, bound to `key`, read at `scope` under the freshness rule firing
    /// applies.
    fn verdict(
        &self,
        (key, name): (&str, &str),
        entry: &TaskEntry,
        scope: &Path,
        expr: &WhenExpr,
        now: Timestamp,
    ) -> Verdict {
        when::evaluate(
            expr,
            scope,
            self.source.as_ref(),
            entry.provider.as_ref(),
            entry.account.as_ref(),
            &self.windows,
        )
        .freshen(
            expr,
            scope,
            self.source.as_ref(),
            stamp(&self.stamps, &self.records, key, name).copied(),
            Some(now),
            true,
        )
    }

    /// Task `name`'s `timing`, its record bound to `key`, with a condition trigger's reading
    /// folded in; any other trigger as given.
    pub fn observe(
        &self,
        (key, name): (&str, &str),
        entry: &TaskEntry,
        scope: &Path,
        timing: TaskTiming,
        now: Timestamp,
    ) -> TaskTiming {
        self.observe_blocking((key, name), entry, scope, timing, now)
            .0
    }

    /// When each window holding back the unmet condition `timing` observed for `entry` next
    /// resets ([`WindowReadings::resets`]), on the windows its readings came from; a condition
    /// not waiting or unknown has none.
    pub fn resets(&self, entry: &TaskEntry, timing: &TaskTiming) -> BTreeMap<String, Timestamp> {
        let (
            Ok(ParsedTrigger {
                trigger: Trigger::Condition { expr, .. },
                ..
            }),
            TaskTimingState::Waiting { readings } | TaskTimingState::Unknown { readings },
        ) = (timing.parsed(), timing.state())
        else {
            return BTreeMap::new();
        };
        self.windows.resets(
            expr,
            entry.provider.as_ref(),
            entry.account.as_ref(),
            &readings.into_iter().collect(),
        )
    }

    fn observe_blocking(
        &self,
        (key, name): (&str, &str),
        entry: &TaskEntry,
        scope: &Path,
        timing: TaskTiming,
        now: Timestamp,
    ) -> (TaskTiming, Option<BlockingTerm>, Vec<String>) {
        let Ok(ParsedTrigger {
            trigger: Trigger::Condition { expr, .. },
            ..
        }) = timing.parsed()
        else {
            return (timing, None, Vec::new());
        };
        let verdict = self.verdict((key, name), entry, scope, expr, now);
        let blocking = (verdict.truth != Some(true))
            .then(|| BlockingTerm::of(expr, &verdict, self.source.as_ref(), scope));
        let mut unmet = Vec::new();
        if blocking.is_some() {
            for leaf in unmet_leaves(expr, &verdict) {
                if !unmet.contains(&leaf.key) {
                    unmet.push(leaf.key.clone());
                }
            }
        }
        // A fan-out task reads its worktrees, never `scope`, so the root's reasons are not its.
        let unread = if entry.each_worktree {
            BTreeMap::new()
        } else {
            verdict.unread_reasons(expr, scope, self.source.as_ref(), Some(now))
        };
        let no_forge = self.no_forge(expr, &unread, scope);
        let timing = timing
            .with_condition(&verdict, stamp(&self.states, &self.records, key, name), now)
            .with_unread(unread, no_forge);
        (timing, blocking, unmet)
    }

    /// The first unread key, in the condition's order, whose probe says its checkout has no
    /// supported forge.
    fn no_forge(
        &self,
        expr: &WhenExpr,
        unread: &BTreeMap<String, String>,
        scope: &Path,
    ) -> Option<String> {
        let source = self.source.as_ref()?;
        expr.terms()
            .map(|term| &term.key)
            .filter(|key| unread.contains_key(*key))
            .find(|key| source.probe_unread_reason(key, scope) == Some(when::UnreadReason::NoForge))
            .cloned()
    }
}

/// The condition term that keeps a waiting task from firing, as the condition's own
/// blocking pick names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockingTerm {
    /// The term's raw key, such as `pr[feature]`.
    pub key: String,
    /// The term's reading; `None` while it is unread.
    pub reading: Option<String>,
    /// The cached pull request number behind a forge key, when the cache holds one.
    pub pr: Option<u64>,
    /// How many other terms are unmet, a repeat of the blocking term's key included.
    pub more: usize,
}

/// A term's reading as the blocking pick names it: `None` while it is unread.
fn term_reading(verdict: &Verdict, key: &str) -> Option<String> {
    if verdict.unread.contains_key(key) {
        return None;
    }
    verdict.readings.get(key).cloned().flatten()
}

/// The condition's leaves that are not met, a repeat of one key included.
fn unmet_leaves<'e>(
    expr: &'e WhenExpr,
    verdict: &'e Verdict,
) -> impl Iterator<Item = &'e when::WhenTerm> + 'e {
    expr.leaves()
        .filter(|(leaf, negated)| {
            leaf.truth(term_reading(verdict, &leaf.key).as_deref())
                .map(|truth| truth != *negated)
                != Some(true)
        })
        .map(|(leaf, _)| leaf)
}

impl BlockingTerm {
    fn of(expr: &WhenExpr, verdict: &Verdict, source: Option<&CiSource>, scope: &Path) -> Self {
        let (term, _) = expr.blocking_term(verdict);
        let more = unmet_leaves(expr, verdict)
            .filter(|leaf| !std::ptr::eq(*leaf, term))
            .count();
        Self {
            key: term.key.clone(),
            reading: term_reading(verdict, &term.key),
            pr: source.and_then(|source| source.term_pr_number(&term.key, scope)),
            more,
        }
    }
}

/// One task's verdict as the room's records state it.
#[derive(Debug)]
pub struct TaskReading {
    /// The cause that puts the task under NEEDS YOU, with its reason.
    pub attention: Option<(Attention, String)>,
    /// Whether the task has fired, by the rule DONE uses.
    pub fired: bool,
    /// What blocks a waiting condition trigger.
    pub blocking: Option<BlockingTerm>,
    /// The key of every unmet term of a waiting condition trigger, each once, in the
    /// condition's order; empty when nothing blocks.
    pub unmet: Vec<String>,
    /// The fire mark that holds a fired task's checkout.
    pub launch: Option<FireMark>,
    /// Relative wording for the task's next fire once any condition trigger is observed.
    pub next_fire: Option<String>,
}

/// The facts a reader cannot take from the room's paths.
pub struct ReadContext<'a> {
    /// A sidebar runs in the room, so forge readings are live.
    pub open: bool,
    /// Each task's run-log stats by name, from the caller's fold over the room's run log.
    pub stats: &'a BTreeMap<String, LoopRunStats>,
    pub now: &'a ZonedDateTime,
}

/// The verdict of every visible task of the room at `root`, whose state and runtime trees
/// the caller names, by task name. Each input (the catalog, the workflow runs, the task record,
/// the condition readings, the run locks) is read once per call, however many tasks the room
/// holds. Machine-wide records (the catalog's machine rows, the task record) are read where
/// every loop reader reads them; an unreadable task record reads as empty here, and
/// `loop list` and `rimz doctor` name it.
pub fn read_room(
    root: &Path,
    state: &StatePaths,
    runtime: &RuntimePaths,
    context: ReadContext<'_>,
) -> BTreeMap<String, TaskReading> {
    let catalog = TaskCatalog::load_room_lenient(root, state);
    read_catalog(&catalog, root, state, runtime, context)
}

/// [`read_room`] over a catalog the caller already loaded for the room at `root`.
pub fn read_catalog(
    catalog: &TaskCatalog,
    root: &Path,
    state: &StatePaths,
    runtime: &RuntimePaths,
    context: ReadContext<'_>,
) -> BTreeMap<String, TaskReading> {
    let ReadContext { open, stats, now } = context;
    let tasks = catalog
        .visible()
        .iter()
        .filter(|(_, task)| task.entry().resolved_root() == root)
        .collect::<Vec<_>>();
    if tasks.is_empty() {
        return BTreeMap::new();
    }
    let names = tasks
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    let stamps = fire::last_stamps(runtime);
    let records = task_record::load().unwrap_or_default();
    let readings = RoomReadings::new(Some(runtime), open, now.timestamp());
    let workflows = list_runs(state);
    // The snapshot lives in the runtime domain the caller names, which `state` may not be bound to.
    let snapshot = {
        let mut state = state.clone();
        state.bind_runtime_checkpoint(runtime);
        crate::store::snapshot::read_fresh_latest(&state).map(|mut snapshot| {
            crate::store::raised::attach(&mut snapshot.agents, &state);
            snapshot
        })
    };
    let supervised = crate::store::run::list(&state.runs_dir).unwrap_or_default();
    let step_agents = StepAgents::new(
        &supervised,
        snapshot
            .as_ref()
            .map_or(&[], |snapshot| &snapshot.agents[..]),
    );
    let running = run_lock::held_tasks(runtime, &records, &names).unwrap_or_default();
    tasks
        .into_iter()
        .map(|(name, task)| {
            let entry = task.entry();
            let run_dir = entry
                .dir
                .as_ref()
                .map(|_| entry.run_dir())
                .unwrap_or_else(|| root.to_path_buf());
            let scope = entry
                .dir
                .as_ref()
                .map_or_else(|| root.to_path_buf(), |_| when_scope(entry));
            let key = task.key_for_root(name, root);
            let record = records.live(&key);
            let id = record.map(|(id, _)| id);
            let timing = TaskTiming::evaluate(
                task.trigger(),
                task.source(),
                stamp(&stamps, &records, &key, name).copied(),
                record.and_then(|(_, record)| record.arming.as_ref()),
                now,
            );
            let (timing, blocking, unmet) =
                readings.observe_blocking((&key, name), entry, &scope, timing, now.timestamp());
            let acting = stats
                .get(name)
                .and_then(|stats| stats.acting.as_ref())
                .filter(|acting| since_wait_armed(Some(entry), acting.record.at));
            let exit = acting.and_then(|acting| acting.record.exit_label());
            let launch = records.launched(entry, &key, &run_dir);
            let fired = fired(task, launch);
            let watcher_live = entry.watch.is_some()
                && signal::watcher_info(runtime, name).ok().flatten().is_some();
            let watcher_lost =
                super::watch_lost(Some(state), name, entry, watcher_live, now.timestamp());
            let facts = Facts {
                holds: capacity_waits(&workflows, id)
                    .filter_map(|(_, _, step)| Hold::of_step(step))
                    .collect(),
                task: Some(TaskFacts {
                    task,
                    timing: Some(&timing),
                    checkout: entry.dir.as_ref().map(|_| run_dir.as_path()),
                    fired,
                    in_progress: run_in_progress(
                        running.contains(name.as_str()).then_some(()),
                        &workflows,
                        id,
                        acting.map(|acting| acting.record.at),
                    )
                    .is_some(),
                    disabled: matches!(timing.arm_state(), ArmState::Disabled(_)),
                    last_failed: acting.is_some_and(|acting| acting.polarity != RunPolarity::Good),
                    exit: exit.as_deref(),
                    strikes: record.map_or(0, |(_, record)| record.strikes),
                    watcher_lost,
                    you: false,
                }),
            };
            let mut attention = decide(&facts);
            if parked_overrides(attention.as_ref().map(|(cause, _)| *cause)) {
                let mut waiting = workflows
                    .iter()
                    .filter(|run| id.is_some_and(|id| started_by(run, id)))
                    .filter_map(|run| {
                        Some((run, run.open.get(&waits_on_user(run, &step_agents)?)?))
                    });
                if let Some((run, step)) = waiting.next() {
                    let (text, tail) =
                        parked_words(waiting_summary(run, step, now.timestamp()), waiting.count());
                    attention = Some((Attention::Parked, format!("{text} {tail}")));
                }
            }
            let reading = TaskReading {
                attention,
                fired,
                blocking,
                unmet,
                launch: launch.filter(|_| fired).cloned(),
                next_fire: timing.next_fire_text(now.timestamp()),
            };
            (name.clone(), reading)
        })
        .collect()
}

/// The room's workflow runs, listed once per [`read_room`] call.
fn list_runs(state: &StatePaths) -> Vec<Record> {
    #[cfg(test)]
    tests::RUN_LISTINGS.set(tests::RUN_LISTINGS.get() + 1);
    crate::store::workflow_run::list(state).unwrap_or_default()
}

/// `<run id> step <n> asking: <summary>` for a run's step that waits on the user, and its age.
fn waiting_summary(run: &Record, step: &OpenStep, now: Timestamp) -> (String, String) {
    run_summary(
        run.id.as_str(),
        &format!("step {}", step.number),
        "asking",
        Some(&step.summary),
        step.opened,
        now,
    )
}

/// The checkout `entry`'s `when` is read at: the one holding its run directory, which a
/// shell `cwd` can name below the checkout's root; the directory itself outside any checkout.
pub fn when_scope(entry: &TaskEntry) -> std::path::PathBuf {
    let dir = entry.run_dir();
    crate::worktree::discover_checkout(&dir)
        .ok()
        .flatten()
        .unwrap_or(dir)
}
