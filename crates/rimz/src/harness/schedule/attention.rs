//! The loop task verdict: whether a task needs you, why, in what words, and what blocks
//! a waiting condition. `rimz loop list`, `loop watch`, MCP `tasks`, and the sidebar decide
//! through this one body. Read-only: it belongs to the sidebar import graph, takes the room's
//! paths from its caller, appends no record, runs no migration, and claims no run or watch
//! lock; its lock probes take only the directory gate the clock pass's probes take.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use jiff::{Timestamp, ZonedDateTime};
use serde::Serialize;

use crate::agents::AgentState;
use crate::config::TaskEntry;
use crate::disk::paths::{RuntimePaths, StatePaths};
use crate::harness::when::{self, CiSource, Verdict, WhenExpr, WindowReadings};
use crate::ids::{HoldKind, TaskId};
use crate::store::run::RunListing;
use crate::store::workflow_run::{OpenStep, Record, StepAgents, Work, waits_on_user};
use crate::theme::fmt::{age_label, checkout_name, one_line};

use super::arming::{ArmState, DisabledReason};
use super::catalog::{LoadedTask, TaskCatalog};
use super::run_log::{LoopRunStats, RunPolarity};
use super::task_record::{self, FireMark, TaskRecords};
use super::{
    ParsedSchedule, ParsedTrigger, Schedule, ScheduleErr, TaskActionKind, TaskKind, TaskTiming,
    TaskTimingState, Trigger, arming, fire, run_lock, signal, strikes,
};

#[cfg(test)]
mod tests;

pub const LATE_GRACE: jiff::SignedDuration = jiff::SignedDuration::from_mins(2);

pub const LATE_SLOT_CAP: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoRoomKind {
    Clock,
    Forge,
}

impl NoRoomKind {
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Clock => "no room open and no loop timer active",
            Self::Forge => {
                "ci and pr readings come from the room's sidebar; the loop timer alone never sees them"
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Paused {
        until: Timestamp,
    },
    Off,
    Invalid(String),
    Asking(String),
    NeedsTrust(String),
    NeedsFix(String),
    NoRoom(NoRoomKind),
    NotEnabled,
    Disabled {
        strikes: u32,
        reason: String,
    },
    CheckoutGone(String),
    Lost(String),
    PrClosed(String),
    NoForge(String),
    Running,
    Late {
        missed: usize,
        capped: bool,
        floor: Timestamp,
    },
    Failing(String),
    Waiting,
    Ok,
}

impl Status {
    pub const fn rank(&self) -> u8 {
        match self {
            Self::Paused { .. } => 0,
            Self::Off => 1,
            Self::Invalid(_) => 2,
            Self::Asking(_) => 3,
            Self::NeedsTrust(_) => 4,
            Self::NeedsFix(_) => 5,
            Self::NoRoom(_) => 6,
            Self::NotEnabled => 7,
            Self::Disabled { .. } => 8,
            Self::CheckoutGone(_) => 9,
            Self::Lost(_) => 10,
            Self::PrClosed(_) => 11,
            Self::NoForge(_) => 12,
            Self::Running => 13,
            Self::Late { .. } => 14,
            Self::Failing(_) => 15,
            Self::Waiting => 16,
            Self::Ok => 17,
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Invalid(reason)
            | Self::Asking(reason)
            | Self::NeedsTrust(reason)
            | Self::NeedsFix(reason)
            | Self::Disabled { reason, .. }
            | Self::CheckoutGone(reason)
            | Self::Lost(reason)
            | Self::PrClosed(reason)
            | Self::NoForge(reason)
            | Self::Failing(reason) => Some(reason.as_str()),
            Self::NoRoom(kind) => Some(kind.reason()),
            Self::Paused { .. }
            | Self::Off
            | Self::NotEnabled
            | Self::Running
            | Self::Late { .. }
            | Self::Waiting
            | Self::Ok => None,
        }
    }
}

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
            hold: crate::store::workflow_run::Hold::Room { reason, kind, .. },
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

struct Causes {
    arm_state: Option<ArmState>,
    needs_fix: Option<String>,
    checkout_gone: Option<String>,
    refused: Option<String>,
    needs_trust: Option<String>,
    other_invalid: Option<String>,
    strikes: Option<(u32, String)>,
    failing: Option<String>,
    pr_closed: Option<String>,
    no_forge: Option<String>,
    lost: Option<String>,
    in_progress: bool,
    fired: bool,
    ok_when_idle: bool,
}

impl Causes {
    fn from_facts(facts: &Facts<'_>) -> Self {
        let needs_fix = facts
            .holds
            .iter()
            .filter(|hold| hold.kind.is_some_and(|kind| kind.needs_fix()))
            .min_by_key(|hold| hold.since)
            .map(|hold| hold.reason.to_owned());
        let Some(row) = facts.task.as_ref() else {
            return Self {
                arm_state: None,
                needs_fix,
                checkout_gone: None,
                refused: None,
                needs_trust: None,
                other_invalid: None,
                strikes: None,
                failing: None,
                pr_closed: None,
                no_forge: None,
                lost: None,
                in_progress: false,
                fired: false,
                ok_when_idle: false,
            };
        };
        let task = row.task;
        let arm_state = row.timing.map(TaskTiming::arm_state);
        let checkout_gone = (!row.fired)
            .then_some(row.checkout)
            .flatten()
            .filter(|dir| !dir.is_dir())
            .map(|dir| format!("checkout {} is gone", checkout_name(dir)));
        let refused = match task.trigger() {
            Err(error @ ScheduleErr::Refused(_)) => Some(format!("invalid: {error}")),
            _ => None,
        };
        let needs_trust = task.held().map(held_attention_label);
        let other_invalid = match task.trigger() {
            Err(ScheduleErr::Refused(_)) => None,
            Err(error) => Some(format!("invalid: {error}")),
            Ok(_) => task.action().err().map(|error| format!("invalid: {error}")),
        };
        let strikes = match arm_state {
            Some(ArmState::Disabled(DisabledReason::Strikes(count))) => {
                Some((count, format!("disabled after {count} strikes")))
            }
            _ => None,
        };
        let failing = (!row.in_progress && !row.disabled && row.last_failed).then(|| {
            let mut parts = Vec::new();
            if let Some(max) = strikes::threshold(task.entry()) {
                parts.push(format!("{}/{max} strikes", row.strikes));
            }
            if let Some(exit) = row.exit {
                parts.push(format!("exit {exit}"));
            }
            parts.join(" · ")
        });
        let pr_closed = closed_pr(row).map(|key| format!("{key} closed without merging"));
        let no_forge = no_forge(row).map(|key| {
            let reason = when::condition::unread_reason(Some(when::UnreadReason::NoForge), None);
            format!("{key}: {reason}")
        });
        let lost = row.watcher_lost.then(|| {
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
            format!("watcher gone{wake}")
        });
        let is_cron = task.trigger().as_ref().is_ok_and(|parsed| {
            matches!(
                parsed.trigger,
                Trigger::Schedule(ParsedSchedule {
                    schedule: Schedule::Cron(_),
                    ..
                })
            )
        });
        let ok_when_idle = task.entry().wait.is_none() && (task.entry().each_worktree || is_cron);
        Self {
            arm_state,
            needs_fix,
            checkout_gone,
            refused,
            needs_trust,
            other_invalid,
            strikes,
            failing,
            pr_closed,
            no_forge,
            lost,
            in_progress: row.in_progress,
            fired: row.fired,
            ok_when_idle,
        }
    }

    fn attention(&self, parked: Option<&str>) -> Option<(Attention, String)> {
        let base = if let Some(reason) = &self.needs_fix {
            Some((Attention::Held, reason.clone()))
        } else if let Some(reason) = &self.checkout_gone {
            Some((Attention::CheckoutGone, reason.clone()))
        } else if let Some(reason) = &self.refused {
            Some((Attention::Invalid, reason.clone()))
        } else if let Some(reason) = &self.needs_trust {
            Some((Attention::Blocked, format!("blocked · {reason}")))
        } else if let Some(reason) = &self.other_invalid {
            Some((Attention::Invalid, reason.clone()))
        } else if let Some((_, reason)) = &self.strikes {
            Some((Attention::Strikes, reason.clone()))
        } else if let Some(detail) = &self.failing {
            let reason = if detail.is_empty() {
                "✗ failing".to_owned()
            } else {
                format!("✗ failing · {detail}")
            };
            Some((Attention::Failing, reason))
        } else if let Some(reason) = &self.pr_closed {
            Some((Attention::PrClosed, reason.clone()))
        } else if let Some(reason) = &self.no_forge {
            Some((Attention::NoForge, reason.clone()))
        } else {
            self.lost
                .as_ref()
                .map(|reason| (Attention::Lost, reason.clone()))
        };
        if parked_overrides(base.as_ref().map(|(cause, _)| *cause))
            && let Some(reason) = parked
        {
            return Some((Attention::Parked, reason.to_owned()));
        }
        base
    }

    fn status(
        &self,
        parked: Option<&str>,
        no_room: Option<NoRoomKind>,
        late: Option<(usize, bool, Timestamp)>,
    ) -> Status {
        if let Some(arm_state) = self.arm_state {
            match arm_state {
                ArmState::Paused(until) => return Status::Paused { until },
                ArmState::Disabled(DisabledReason::NotEnabledHere | DisabledReason::Strikes(_)) => {
                }
                ArmState::Disabled(_) => return Status::Off,
                ArmState::Live => {}
            }
        }
        if let Some(reason) = &self.refused {
            return Status::Invalid(reason.clone());
        }
        if self.needs_trust.is_none()
            && let Some(reason) = &self.other_invalid
        {
            return Status::Invalid(reason.clone());
        }
        if let Some(reason) = parked {
            return Status::Asking(reason.to_owned());
        }
        if let Some(reason) = &self.needs_trust {
            return Status::NeedsTrust(reason.clone());
        }
        if let Some(reason) = &self.needs_fix {
            return Status::NeedsFix(reason.clone());
        }
        if let Some(kind) = no_room {
            return Status::NoRoom(kind);
        }
        if self.arm_state == Some(ArmState::Disabled(DisabledReason::NotEnabledHere)) {
            return Status::NotEnabled;
        }
        if let Some((strikes, reason)) = &self.strikes {
            return Status::Disabled {
                strikes: *strikes,
                reason: reason.clone(),
            };
        }
        if let Some(reason) = &self.checkout_gone {
            return Status::CheckoutGone(reason.clone());
        }
        if let Some(reason) = &self.lost {
            return Status::Lost(reason.clone());
        }
        if let Some(reason) = &self.pr_closed {
            return Status::PrClosed(reason.clone());
        }
        if let Some(reason) = &self.no_forge {
            return Status::NoForge(reason.clone());
        }
        if self.in_progress {
            return Status::Running;
        }
        if let Some((missed, capped, floor)) = late {
            return Status::Late {
                missed,
                capped,
                floor,
            };
        }
        if let Some(detail) = &self.failing {
            let reason = if detail.is_empty() {
                "last run failed".to_owned()
            } else {
                detail.clone()
            };
            return Status::Failing(reason);
        }
        if self.fired || self.ok_when_idle {
            return Status::Ok;
        }
        Status::Waiting
    }
}

/// The cause that needs you and its reason, by priority: a hold that needs a fix, an
/// unfired task's gone checkout, a refused row, a blocked project, an invalid trigger
/// or action, strikes, failing, a waiting one-off's pull request closed without merging,
/// a live condition key whose checkout has no supported forge, a lost watcher.
pub fn decide(facts: &Facts<'_>) -> Option<(Attention, String)> {
    Causes::from_facts(facts).attention(None)
}

fn held_attention_label(refusal: &crate::trust::HeldItemRefusal) -> String {
    let base = if refusal.requested().is_some() {
        format!(
            "reaches {} {}",
            refusal.held().display_escaped(),
            refusal.state().as_str()
        )
    } else {
        format!(
            "{} {}",
            refusal.held().display_escaped(),
            refusal.state().as_str()
        )
    };
    if refusal.state() == crate::trust::ItemState::Unreadable
        && let Some(reason) = refusal.reason()
    {
        format!("{base}: {}", one_line(reason))
    } else {
        base
    }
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

/// Condition evaluation folded onto a task's timing, with the blocking detail and window resets.
struct ConditionObservation {
    timing: TaskTiming,
    blocking: Option<BlockingTerm>,
    unmet: Vec<String>,
    resets: BTreeMap<String, Timestamp>,
}

/// Condition caches read once per room and shared across its condition tasks without
/// duplicating `stamps` or `records`.
struct ConditionReadings<'a> {
    source: Option<CiSource>,
    windows: WindowReadings<'a>,
    states: BTreeMap<String, when::WhenState>,
}

impl<'a> ConditionReadings<'a> {
    fn new(runtime: Option<&'a RuntimePaths>, open: bool, now: Timestamp) -> Self {
        Self {
            source: runtime.filter(|_| open).map(CiSource::read),
            windows: WindowReadings::new(runtime, now),
            states: runtime.map(fire::last_when_states).unwrap_or_default(),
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
        (stamps, records): (&BTreeMap<String, Timestamp>, &TaskRecords),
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
            stamp(stamps, records, key, name).copied(),
            Some(now),
            true,
        )
    }

    fn observe_blocking(
        &self,
        (key, name): (&str, &str),
        entry: &TaskEntry,
        scope: &Path,
        timing: TaskTiming,
        (stamps, records): (&BTreeMap<String, Timestamp>, &TaskRecords),
        now: Timestamp,
    ) -> ConditionObservation {
        let Ok(ParsedTrigger {
            trigger: Trigger::Condition { expr, hold },
            ..
        }) = timing.parsed()
        else {
            return ConditionObservation {
                timing,
                blocking: None,
                unmet: Vec::new(),
                resets: BTreeMap::new(),
            };
        };
        if entry.each_worktree
            && matches!(
                timing.state(),
                TaskTimingState::NoOccurrence | TaskTimingState::Unarmed
            )
            && self.all_owned_checkouts_latched((key, name), entry, expr, *hold, records)
        {
            return ConditionObservation {
                timing: timing.mark_fired(),
                blocking: None,
                unmet: Vec::new(),
                resets: BTreeMap::new(),
            };
        }
        let armed = matches!(timing.state(), TaskTimingState::NoOccurrence);
        let verdict = self.verdict((key, name), entry, scope, expr, (stamps, records), now);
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
        let resets = if armed && verdict.truth != Some(true) {
            self.windows.resets(
                expr,
                entry.provider.as_ref(),
                entry.account.as_ref(),
                &verdict.readings,
            )
        } else {
            BTreeMap::new()
        };
        let cached = stamp(&self.states, records, key, name);
        let durable = records.live(key).and_then(|(_, record)| {
            record
                .condition_latches
                .get(&task_record::checkout_key(None))
        });
        let durable_latched =
            fire::condition_latched(expr, *hold, &entry.run_dir(), cached, durable);
        let latched_state = durable_latched.then(|| when::WhenState {
            fingerprint: None,
            since: cached.map_or(now, |state| state.since),
            fired: true,
        });
        let timing = timing
            .with_condition(&verdict, latched_state.as_ref().or(cached), now)
            .with_unread(unread, no_forge);
        ConditionObservation {
            timing,
            blocking,
            unmet,
            resets,
        }
    }

    fn all_owned_checkouts_latched(
        &self,
        (key, name): (&str, &str),
        entry: &TaskEntry,
        expr: &WhenExpr,
        hold: Option<std::time::Duration>,
        records: &TaskRecords,
    ) -> bool {
        let record = records.live(key).map(|(_, record)| record);
        let fanned_latch = record.is_some_and(|record| {
            record
                .condition_latches
                .keys()
                .any(|checkout| !checkout.is_empty())
        });
        if !fanned_latch {
            return false;
        }
        let Ok(worktrees) = crate::worktree::discover_owned_cached(&entry.resolved_root()) else {
            return false;
        };
        if worktrees.is_empty() {
            return false;
        }
        let run_dir = entry.run_dir();
        worktrees.iter().all(|worktree| {
            let checkout =
                crate::utils::path::normalize_path_lexical(&worktree.marker.worktree_path);
            let state = fire::stamped_by_key(&self.states, records, key, name, Some(&checkout));
            let durable = record.and_then(|record| {
                record
                    .condition_latches
                    .get(&task_record::checkout_key(Some(&checkout)))
            });
            fire::condition_latched(expr, hold, &run_dir, state, durable)
        })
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

/// A room's condition readings, read once and shared by each task's observation.
pub struct RoomReadings<'a> {
    conditions: ConditionReadings<'a>,
    stamps: BTreeMap<String, Timestamp>,
    records: std::sync::Arc<TaskRecords>,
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
            conditions: ConditionReadings::new(runtime, open, now),
            stamps: runtime.map(fire::last_stamps).unwrap_or_default(),
            records: task_record::load().unwrap_or_default(),
        }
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
        self.conditions
            .observe_blocking(
                (key, name),
                entry,
                scope,
                timing,
                (&self.stamps, &self.records),
                now,
            )
            .timing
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

/// One task's timing, condition readings, active run, and attention verdict as the room's
/// records state them.
#[derive(Debug)]
pub struct TaskReading<H = ()> {
    /// The task's live record id, when bound.
    pub id: Option<TaskId>,
    /// The directory the task's fires run in (its `dir`, else the room root).
    pub run_dir: PathBuf,
    /// Parsed trigger, arm state, next timestamp, condition count, and unread reasons.
    pub timing: TaskTiming,
    /// When each window holding back an unmet condition next resets.
    pub resets: BTreeMap<String, Timestamp>,
    /// The cause that puts the task under NEEDS YOU, with its reason.
    pub attention: Option<(Attention, String)>,
    pub status: Status,
    /// Whether the task has fired, by the rule DONE uses.
    pub fired: bool,
    /// What blocks a waiting condition trigger.
    pub blocking: Option<BlockingTerm>,
    /// The key of every unmet term of a waiting condition trigger, each once, in the
    /// condition's order; empty when nothing blocks.
    pub unmet: Vec<String>,
    /// The fire mark that holds a fired task's checkout.
    pub launch: Option<FireMark>,
    /// Active run holding a lock or executing a live workflow run.
    pub in_progress: Option<InProgress<H>>,
    /// Consecutive failure count from the live task record.
    pub strikes: u32,
    /// Live watcher process id for a watched command task.
    pub watcher_pid: Option<u32>,
    /// Whether a watched command task's watcher is missing past grace with no terminal verdict.
    pub watcher_lost: bool,
}

/// Per-task inputs supplied by the caller to [`RoomReader::evaluate`].
pub struct TaskInput<'a, H = ()> {
    /// The task's folded run-log stats for this room, if any.
    pub stats: Option<&'a LoopRunStats>,
    /// Held run-lock info from the caller's lock probe (`None` when no lock is held).
    pub lock: Option<H>,
}

#[derive(Default)]
pub struct RoomStepAgents {
    runs: RunListing,
    agents: Arc<Vec<AgentState>>,
}

impl RoomStepAgents {
    pub fn read(state: &StatePaths) -> Self {
        let agents = crate::store::snapshot::read_fresh_latest(state)
            .or_else(|| crate::store::snapshot::build_from(state).ok())
            .map(|mut snapshot| {
                crate::store::raised::attach(&mut snapshot.agents, state);
                snapshot.agents
            })
            .unwrap_or_default();
        let runs = crate::store::run::listing(&state.runs_dir).unwrap_or_default();
        Self { runs, agents }
    }

    pub fn step_agents(&self) -> StepAgents<'_> {
        StepAgents::new(&self.runs, &self.agents)
    }
}

/// Room-scoped read-only state reused across every task evaluated in one room, or built for
/// a single task. Fire stamps, condition caches, workflow runs, and step agents load lazily at
/// most once.
pub struct RoomReader<'a> {
    root: &'a Path,
    state: Option<&'a StatePaths>,
    runtime: Option<&'a RuntimePaths>,
    records: &'a TaskRecords,
    open: bool,
    timer_active: bool,
    rotated_floor: Option<Timestamp>,
    now: &'a ZonedDateTime,
    stamps: OnceCell<BTreeMap<String, Timestamp>>,
    conditions: OnceCell<ConditionReadings<'a>>,
    workflows: OnceCell<Arc<[Record]>>,
    agents: OnceCell<RoomStepAgents>,
}

impl<'a> RoomReader<'a> {
    pub fn new(
        root: &'a Path,
        state: Option<&'a StatePaths>,
        runtime: Option<&'a RuntimePaths>,
        records: &'a TaskRecords,
        open: bool,
        now: &'a ZonedDateTime,
    ) -> Self {
        Self {
            root,
            state,
            runtime,
            records,
            open,
            timer_active: false,
            rotated_floor: None,
            now,
            stamps: OnceCell::new(),
            conditions: OnceCell::new(),
            workflows: OnceCell::new(),
            agents: OnceCell::new(),
        }
    }

    pub fn with_timer_active(mut self, timer_active: bool) -> Self {
        self.timer_active = timer_active;
        self
    }

    pub fn with_rotated_floor(mut self, rotated_floor: Option<Timestamp>) -> Self {
        self.rotated_floor = rotated_floor;
        self
    }

    /// The room's workflow runs, listed at most once per reader.
    pub fn workflows(&self) -> &[Record] {
        self.workflows
            .get_or_init(|| self.state.map(list_runs).unwrap_or_default())
    }

    /// The room's supervised runs and event-current agents for workflow asking checks, read at
    /// most once per reader.
    pub fn step_agents(&self) -> StepAgents<'_> {
        self.agents
            .get_or_init(|| {
                let Some(state) = self.state else {
                    return RoomStepAgents::default();
                };
                // Both `latest.json` and `rollup.json` live in the runtime domain the caller names,
                // which `state` may not be bound to.
                let mut state = state.clone();
                if let Some(runtime) = self.runtime {
                    state.bind_runtime_checkpoint(runtime);
                }
                RoomStepAgents::read(&state)
            })
            .step_agents()
    }

    /// Evaluate one task's timing, condition readings, active run, and attention verdict against
    /// this room's read-only state and the caller-supplied `input`.
    pub fn evaluate<H>(
        &self,
        name: &str,
        task: &LoadedTask,
        input: TaskInput<'_, H>,
    ) -> TaskReading<H> {
        let entry = task.entry();
        let run_dir = entry
            .dir
            .as_ref()
            .map(|_| entry.run_dir())
            .unwrap_or_else(|| self.root.to_path_buf());
        let scope = entry
            .dir
            .as_ref()
            .map_or_else(|| self.root.to_path_buf(), |_| when_scope(entry));
        let key = task.key_for_root(name, self.root);
        let record = self.records.live(&key);
        let id = record.map(|(id, _)| id);
        let stamps = self
            .stamps
            .get_or_init(|| self.runtime.map(fire::last_stamps).unwrap_or_default());
        let timing = TaskTiming::evaluate(
            task.trigger(),
            task.source(),
            task.held(),
            stamp(stamps, self.records, &key, name).copied(),
            record.and_then(|(_, record)| record.arming.as_ref()),
            self.now,
        );
        let ConditionObservation {
            timing,
            blocking,
            unmet,
            resets,
        } = if timing
            .parsed()
            .is_ok_and(|parsed| matches!(parsed.trigger, Trigger::Condition { .. }))
        {
            let conditions = self.conditions.get_or_init(|| {
                ConditionReadings::new(self.runtime, self.open, self.now.timestamp())
            });
            conditions.observe_blocking(
                (&key, name),
                entry,
                &scope,
                timing,
                (stamps, self.records),
                self.now.timestamp(),
            )
        } else {
            ConditionObservation {
                timing,
                blocking: None,
                unmet: Vec::new(),
                resets: BTreeMap::new(),
            }
        };
        let acting = input
            .stats
            .and_then(|stats| stats.acting.as_ref())
            .filter(|acting| since_wait_armed(Some(entry), acting.record.at));
        let exit = acting.and_then(|acting| acting.record.exit_label());
        let launch = self.records.launched(entry, &key, &run_dir);
        let fired = fired(task, launch);
        let watcher_pid = entry
            .watch
            .is_some()
            .then(|| {
                self.runtime
                    .and_then(|runtime| signal::watcher_info(runtime, name).ok().flatten())
            })
            .flatten()
            .map(|info| info.pid);
        let watcher_lost = super::watch_lost(
            self.state,
            name,
            entry,
            watcher_pid.is_some(),
            self.now.timestamp(),
        );
        let workflows = self.workflows();
        let in_progress = run_in_progress(
            input.lock,
            workflows,
            id,
            acting.map(|acting| acting.record.at),
        );
        let strikes = record.map_or(0, |(_, record)| record.strikes);
        let facts = Facts {
            holds: capacity_waits(workflows, id)
                .filter_map(|(_, _, step)| Hold::of_step(step))
                .collect(),
            task: Some(TaskFacts {
                task,
                timing: Some(&timing),
                checkout: entry.dir.as_ref().map(|_| run_dir.as_path()),
                fired,
                in_progress: in_progress.is_some(),
                disabled: matches!(timing.arm_state(), ArmState::Disabled(_)),
                last_failed: acting.is_some_and(|acting| acting.polarity != RunPolarity::Good),
                exit: exit.as_deref(),
                strikes,
                watcher_lost,
                you: false,
            }),
        };
        let causes = Causes::from_facts(&facts);
        let parked = if let Some(id) = id
            && workflows
                .iter()
                .any(|run| run.ended.is_none() && started_by(run, id))
        {
            let step_agents = self.step_agents();
            let mut waiting = workflows
                .iter()
                .filter(|run| started_by(run, id))
                .filter_map(|run| Some((run, run.open.get(&waits_on_user(run, &step_agents)?)?)));
            waiting.next().map(|(run, step)| {
                let (text, tail) = parked_words(
                    waiting_summary(run, step, self.now.timestamp()),
                    waiting.count(),
                );
                format!("{text} {tail}")
            })
        } else {
            None
        };
        let attention = causes.attention(parked.as_deref());
        let no_room = no_room_kind(task, fired, self.open, self.timer_active);
        let late = (timing.arm_state() == ArmState::Live && in_progress.is_none())
            .then(|| {
                let Ok(ParsedTrigger {
                    trigger:
                        Trigger::Schedule(ParsedSchedule {
                            schedule: Schedule::Cron(spec),
                            ..
                        }),
                    ..
                }) = task.trigger()
                else {
                    return None;
                };
                let held_once = launch.is_some()
                    || (entry.each_worktree
                        && entry.dedupes_checkout()
                        && record.is_some_and(|(_, rec)| {
                            rec.marks.values().any(FireMark::holds_checkout)
                        }));
                if held_once {
                    return None;
                }
                let quiet_at = record
                    .and_then(|(_, rec)| rec.quiet.as_ref())
                    .filter(|quiet| {
                        quiet
                            .last
                            .root
                            .as_deref()
                            .is_none_or(|root| root == self.root)
                    })
                    .map(|quiet| quiet.last.at);
                let scheduled_at =
                    record.and_then(|(_, rec)| rec.scheduled.values().copied().max());
                let stats_floor = input.stats.and_then(|stats| stats.last_floor);
                let arming_at = arming::arming_edge(
                    record.and_then(|(_, rec)| rec.arming.as_ref()),
                    self.now.timestamp(),
                );
                let floor = [quiet_at, scheduled_at, stats_floor, arming_at]
                    .into_iter()
                    .flatten()
                    .max()
                    .or_else(|| stamp(stamps, self.records, &key, name).copied())?;
                let floor = self
                    .rotated_floor
                    .map_or(floor, |rotated| floor.max(rotated));
                let missed = spec.missed_slots(floor, self.now, LATE_GRACE, LATE_SLOT_CAP);
                (missed.count > 0).then_some((missed.count, missed.capped, floor))
            })
            .flatten();
        let status = causes.status(parked.as_deref(), no_room, late);
        TaskReading {
            id: id.cloned(),
            run_dir,
            timing,
            resets,
            attention,
            status,
            fired,
            blocking,
            unmet,
            launch: launch.filter(|_| fired).cloned(),
            in_progress,
            strikes,
            watcher_pid,
            watcher_lost,
        }
    }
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
    let records = task_record::load().unwrap_or_default();
    let reader = RoomReader::new(root, Some(state), Some(runtime), &records, open, now);
    let running = run_lock::held_tasks(runtime, &records, &names).unwrap_or_default();
    tasks
        .into_iter()
        .map(|(name, task)| {
            let reading = reader.evaluate(
                name,
                task,
                TaskInput {
                    stats: stats.get(name),
                    lock: running.contains(name.as_str()).then_some(()),
                },
            );
            (name.clone(), reading)
        })
        .collect()
}

fn no_room_kind(
    task: &LoadedTask,
    fired: bool,
    open: bool,
    timer_active: bool,
) -> Option<NoRoomKind> {
    if fired || open {
        return None;
    }
    let Ok(parsed) = task.trigger() else {
        return None;
    };
    match &parsed.trigger {
        Trigger::Condition { expr, .. } if expr.reads_forge() => Some(NoRoomKind::Forge),
        Trigger::Schedule(_) | Trigger::Condition { .. } if !timer_active => {
            Some(NoRoomKind::Clock)
        }
        _ => None,
    }
}

/// The room's workflow runs, listed once per [`RoomReader`].
fn list_runs(state: &StatePaths) -> Arc<[Record]> {
    #[cfg(test)]
    tests::RUN_LISTINGS.set(tests::RUN_LISTINGS.get() + 1);
    crate::store::workflow_run::listing(state).unwrap_or_default()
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
