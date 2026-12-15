//! The advance: owed stops, user-wait timer pauses and team launch widening, expiries, what the
//! room shows of each step's work, a script pass, and the starts, round after round until a round
//! moves nothing.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use jiff::Timestamp;
use serde_json::{Value, json};

use super::pass::run_failure;
use super::room::{Admit, Ending as LaunchEnding, Launched, Pin, Seen, StepFacts, StepScope};
use super::{
    Change, Run, STARTS, Status, block_of, failed, failure, files, first_attempt, pass, to_value,
};
use crate::agents::WorkflowTier;
use crate::harness::block::{
    AgentResult, BlockName, Cause, ScheduleResult, TeamResult, WatchResult,
};
use crate::store::workflow_run::{
    DroppedStep, Ending, Entry, Event, Hold, OpenStep, Origin, Paused, Process, Record, Settled,
    Stop, WatchLook, Work,
};

type TimerState = (Option<Timestamp>, Option<Paused>);

pub(super) fn advance(run: &Run<'_>) -> Result<Status> {
    let status = advance_rounds(run);
    run.flush();
    status
}

fn advance_rounds(run: &Run<'_>) -> Result<Status> {
    loop {
        let mut moved = carry_stops(run)?;
        let before = run.load()?;
        if before.ended.is_some() {
            let seen = run.room.launches(run.id)?;
            let after = run.load()?;
            sweep(run, &after, &seen);
            if !moved && after.ended.is_some() {
                return Ok(status(&after));
            }
            continue;
        }
        // Read the record and dead starters before listing launches (R5), then reuse the listing
        // for stray sweep (against a post-listing record), wait-pause/team-seat sync, and step
        // observation (both judged against `before`).
        let lost = dead_starters(run, &before);
        let seen = run.room.launches(run.id)?;
        let after = run.load()?;
        sweep(run, &after, &seen);
        if after.ended.is_some() {
            continue;
        }
        moved |= sync_waits(run, &before, &seen)?;
        moved |= expire(run)?;
        if run.load()?.ended.is_some() {
            continue;
        }
        moved |= observe(run, &before, &lost, &seen)?;
        moved |= pass::pass(run)?;
        // A stop owed this round, a settled team's seats among them, lands before a launch.
        moved |= carry_stops(run)?;
        moved |= begin(run)?;
        if !moved {
            return Ok(status(&run.load()?));
        }
    }
}

fn dead_starters(run: &Run<'_>, record: &Record) -> BTreeSet<u64> {
    record
        .open
        .values()
        .filter(|step| matches!(&step.work, Work::Starting { starter } if !run.room.alive(starter)))
        .map(|step| step.number)
        .collect()
}

fn status(record: &Record) -> Status {
    let held = record.open.values().filter_map(|step| match step.work {
        Work::Held {
            hold: Hold::Room { .. },
            ..
        } => enclosing(record, step).0,
        _ => None,
    });
    let sleeping = record.open.values().filter_map(|step| match step.work {
        Work::Sleep { until } => Some(until),
        _ => None,
    });
    let active_run = record
        .bounds
        .paused
        .is_none()
        .then_some(record.bounds.expires)
        .flatten();
    let next = record
        .open
        .values()
        .filter_map(|step| step.paused.is_none().then_some(step.expires).flatten())
        .chain(active_run)
        .chain(held)
        .chain(sleeping)
        .min();
    Status {
        ended: record.ended.as_ref().map(|ended| ended.ending.clone()),
        next: record.ended.is_none().then_some(next).flatten(),
    }
}

/// Carry out each owed stop off the lock, and strike those that succeeded: a process's once it
/// reads dead.
fn carry_stops(run: &Run<'_>) -> Result<bool> {
    let record = run.load()?;
    let struck: Vec<Stop> = record
        .owed
        .iter()
        .filter(|stop| {
            let (stopped, process) = match stop {
                Stop::Launches { launches } => (run.room.stop_launches(launches), None),
                Stop::Process { process } => (run.room.kill(process, false), Some(process)),
                Stop::Group { process } => (run.room.kill(process, true), Some(process)),
            };
            stopped
                .inspect_err(|error| tracing::warn!(%error, ?stop, "a workflow run's stop failed"))
                .is_ok()
                && process.is_none_or(|process| !run.room.alive(process))
        })
        .cloned()
        .collect();
    if struck.is_empty() {
        return Ok(false);
    }
    let now = run.room.now();
    run.publish(|_, change| {
        for stop in struck {
            if let Some(at) = change.next.owed.iter().position(|owed| *owed == stop) {
                change.next.owed.remove(at);
                change.entries.push(Entry {
                    at: now,
                    event: Event::Stop { stop },
                });
            }
        }
        Some(())
    })?;
    Ok(true)
}

/// Stop every live launch under a pin the record does not hold (R7): an older attempt's, a
/// settled step's, an ended run's. `record` is read after `seen` was listed: every launch is
/// published `Starting` before it is made, so such a record holds every pin a live process
/// launched under.
fn sweep(run: &Run<'_>, record: &Record, seen: &[Seen]) {
    let strays: Vec<String> = seen
        .iter()
        .filter(|seen| seen.alive && !record.holds(&seen.pin))
        .map(|seen| seen.launch.clone())
        .collect();
    if !strays.is_empty()
        && let Err(error) = run.room.stop_launches(&strays)
    {
        tracing::warn!(%error, "stopping a workflow run's stray launches failed");
    }
}

/// Widen open team steps' recorded launches to the live seats the room lists, mark timers covered
/// by a waiting agent or team step paused, and move cleared timers forward by the elapsed wait.
/// Runs before `expire` so a late pass that sees an open wait pauses the timer before judging it.
fn sync_waits(run: &Run<'_>, record: &Record, seen: &[Seen]) -> Result<bool> {
    let mut widened: Vec<(u64, u32, Work, Work)> = Vec::new();
    for step in record.open.values() {
        if block_of(step) != Some(BlockName::Team) {
            continue;
        }
        let Work::Launch { launches, handle } = &step.work else {
            continue;
        };
        let step_pin = pin(run, step);
        let mut next_launches = launches.clone();
        for item in seen
            .iter()
            .filter(|item| item.alive && item.pin == step_pin)
        {
            if !next_launches.contains(&item.launch) {
                next_launches.push(item.launch.clone());
            }
        }
        if next_launches != *launches {
            widened.push((
                step.number,
                step.attempt,
                step.work.clone(),
                Work::Launch {
                    launches: next_launches,
                    handle: handle.clone(),
                },
            ));
        }
    }

    let raw_waiting: Vec<(u64, Timestamp, Timestamp)> = record
        .open
        .values()
        .filter(|step| matches!(block_of(step), Some(BlockName::Agent | BlockName::Team)))
        .filter(|step| matches!(step.work, Work::Starting { .. } | Work::Launch { .. }))
        .filter_map(|step| {
            let step_pin = pin(run, step);
            let earliest = seen
                .iter()
                .filter(|item| item.alive && item.pin == step_pin)
                .filter_map(|item| item.asking)
                .min()?;
            Some((step.number, step.opened, earliest))
        })
        .collect();

    let has_timer = record.bounds.expires.is_some()
        || record.bounds.paused.is_some()
        || record
            .open
            .values()
            .any(|step| step.expires.is_some() || step.paused.is_some());
    let has_paused =
        record.bounds.paused.is_some() || record.open.values().any(|step| step.paused.is_some());

    let mut step_timers: Vec<(u64, TimerState, TimerState)> = Vec::new();
    let mut run_timer: Option<(TimerState, TimerState)> = None;
    if has_timer && (has_paused || !raw_waiting.is_empty()) {
        let now = run.room.now();
        let waiting: Vec<(Timestamp, u64)> = raw_waiting
            .into_iter()
            .map(|(step, opened, asking)| (asking.max(opened).min(now), step))
            .collect();
        for step in record.open.values() {
            let old = (step.expires, step.paused);
            if old == (None, None) {
                continue;
            }
            let covered: Vec<(Timestamp, u64)> = match block_of(step) {
                Some(BlockName::Agent | BlockName::Team) => waiting
                    .iter()
                    .copied()
                    .filter(|(_, number)| *number == step.number)
                    .collect(),
                Some(BlockName::Workflow) => waiting
                    .iter()
                    .copied()
                    .filter(|(_, number)| ancestors(record, *number).contains(&step.number))
                    .collect(),
                _ => Vec::new(),
            };
            let next = next_timer(step.expires, step.paused, &covered, now);
            if next != old {
                step_timers.push((step.number, old, next));
            }
        }
        let old_run = (record.bounds.expires, record.bounds.paused);
        let next_run = next_timer(record.bounds.expires, record.bounds.paused, &waiting, now);
        if next_run != old_run {
            run_timer = Some((old_run, next_run));
        }
    }

    if widened.is_empty() && step_timers.is_empty() && run_timer.is_none() {
        return Ok(false);
    }

    let published = run.publish(|on_disk, change| {
        if on_disk.ended.is_some() {
            return None;
        }
        let mut wrote = false;
        for (number, attempt, old_work, new_work) in &widened {
            if on_disk
                .open
                .get(number)
                .is_some_and(|open| open.attempt == *attempt && open.work == *old_work)
                && let Some(open) = change.next.open.get_mut(number)
            {
                open.work = new_work.clone();
                wrote = true;
            }
        }
        for (number, old_pair, new_pair) in &step_timers {
            if on_disk
                .open
                .get(number)
                .is_some_and(|open| (open.expires, open.paused) == *old_pair)
                && let Some(open) = change.next.open.get_mut(number)
            {
                open.expires = new_pair.0;
                open.paused = new_pair.1;
                wrote = true;
            }
        }
        if let Some((old_pair, new_pair)) = run_timer
            && (on_disk.bounds.expires, on_disk.bounds.paused) == old_pair
        {
            change.next.bounds.expires = new_pair.0;
            change.next.bounds.paused = new_pair.1;
            wrote = true;
        }
        wrote.then_some(())
    })?;
    Ok(published.is_some())
}

/// Next `(expires, paused)` for one timer given its covered waiting steps (`(since, step)`).
fn next_timer(
    expires: Option<Timestamp>,
    paused: Option<Paused>,
    waiting: &[(Timestamp, u64)],
    now: Timestamp,
) -> TimerState {
    let Some(instant) = expires else {
        return (None, None);
    };
    let earliest = waiting.iter().copied().min();
    match (paused, earliest) {
        (None, None) => (Some(instant), None),
        (None, Some((since, step))) if since < instant => {
            (Some(instant), Some(Paused { since, step }))
        }
        (None, Some(_)) => (Some(instant), None),
        (Some(mark), Some((_, fallback))) => {
            let step = if waiting.iter().any(|(_, step)| *step == mark.step) {
                mark.step
            } else {
                fallback
            };
            (
                Some(instant),
                Some(Paused {
                    since: mark.since,
                    step,
                }),
            )
        }
        (Some(mark), None) => {
            let span = now
                .duration_since(mark.since)
                .max(jiff::SignedDuration::ZERO);
            let moved = instant.checked_add(span).unwrap_or(Timestamp::MAX);
            (Some(moved), None)
        }
    }
}

/// R16 and R17: the run's unpaused expiry ends it; a step's unpaused expiry writes its `timeout`
/// failure and owes its stop; a `workflow` call's, only when every line is covered, also drops
/// the steps under it.
fn expire(run: &Run<'_>) -> Result<bool> {
    let record = run.load()?;
    let now = run.room.now();
    if record.bounds.paused.is_none() && record.bounds.expires.is_some_and(|at| at <= now) {
        run.publish(|on_disk, change| {
            let reason = "the run ran past its timeout".to_owned();
            let failure = run_failure(Cause::Timeout, reason.clone(), None);
            let past = on_disk.bounds.paused.is_none()
                && on_disk.bounds.expires.is_some_and(|at| at <= now);
            (on_disk.ended.is_none() && past).then(|| {
                change.end(
                    Ending::Failed {
                        reason,
                        step: None,
                        failure: Some(to_value(&failure)),
                        launch_refused: false,
                    },
                    now,
                );
            })
        })?;
        return Ok(true);
    }
    let quiet = |record: &Record| record.covered == Some(record.log.lines);
    let due: Vec<OpenStep> = record
        .open
        .values()
        .filter(|step| step.paused.is_none() && step.expires.is_some_and(|at| at <= now))
        .filter(|step| block_of(step) != Some(BlockName::Workflow) || quiet(&record))
        .cloned()
        .collect();
    if due.is_empty() {
        return Ok(false);
    }
    let mut facts_by_step = BTreeMap::new();
    let mut watch_looks = BTreeMap::new();
    for step in &due {
        match block_of(step) {
            Some(block @ (BlockName::Agent | BlockName::Team))
                if matches!(step.work, Work::Starting { .. } | Work::Launch { .. }) =>
            {
                facts_by_step.insert(
                    step.number,
                    run.room.step_facts(block, &pin(run, step), true),
                );
            }
            Some(BlockName::Watch) => {
                if let Some(when) = step.object.get("when").and_then(Value::as_str) {
                    let look = run.room.look(when, &record.place(step), step.opened);
                    if look.truth == Some(false) && !look.readings.is_empty() {
                        watch_looks.insert(
                            step.number,
                            WatchLook {
                                at: now,
                                readings: look.readings,
                            },
                        );
                    }
                }
            }
            _ => {}
        }
    }
    run.publish(|on_disk, change| {
        if on_disk.ended.is_some() {
            return None;
        }
        for step in &due {
            if change.next.open.get(&step.number) != Some(step) {
                continue;
            }
            let block = block_of(step);
            let dropped = if block == Some(BlockName::Workflow) {
                if !quiet(on_disk) {
                    continue;
                }
                drop_under(change, step.number)
            } else {
                Vec::new()
            };
            let facts = facts_by_step.remove(&step.number).unwrap_or_default();
            let last_look = (block == Some(BlockName::Watch))
                .then(|| {
                    watch_looks
                        .remove(&step.number)
                        .or_else(|| step.last_look.clone())
                })
                .flatten();
            let timeout = step
                .object
                .get("timeout")
                .and_then(Value::as_str)
                .unwrap_or("?");
            let reason = match &step.work {
                Work::Held {
                    hold: Hold::Parallel,
                    ..
                } => format!(
                    "the call ran past its timeout of {timeout} while held by the run's parallel cap"
                ),
                Work::Held {
                    hold: Hold::Room { reason, .. },
                    ..
                } => format!(
                    "the call ran past its timeout of {timeout} while held by the room: {reason}"
                ),
                _ => format!("the call ran past its timeout of {timeout}"),
            };
            let mut failure = failure(step, Cause::Timeout, reason);
            if failure.handle.is_none() {
                failure.handle = facts.agent.as_ref().and_then(|agent| agent.handle.clone());
            }
            if block == Some(BlockName::Shell) {
                let log = super::command::output_log(&run.paths, step.number);
                failure.output = Some(log.display().to_string());
            }
            if matches!(step.work, Work::Starting { .. })
                && matches!(block, Some(BlockName::Agent | BlockName::Team))
            {
                record_start(change, step.number, step.attempt, now);
            }
            change.owe(&step.work);
            change.settle_with(
                step.number,
                failed(&failure),
                now,
                facts,
                last_look,
                dropped,
            );
        }
        Some(())
    })?;
    Ok(true)
}

/// Drop every step open under the `workflow` call `number`, at any depth, its work owed, and
/// return the dropped steps in ascending number order.
fn drop_under(change: &mut Change, number: u64) -> Vec<DroppedStep> {
    let under: Vec<u64> = change
        .next
        .open
        .keys()
        .copied()
        .filter(|step| ancestors(&change.next, *step).contains(&number))
        .collect();
    let mut dropped = Vec::with_capacity(under.len());
    for step in under {
        if let Some(step) = change.next.open.remove(&step) {
            change.owe(&step.work);
            dropped.push(DroppedStep {
                number: step.number,
                block: step.block,
                summary: step.summary,
            });
        }
    }
    dropped
}

fn ancestors(record: &Record, number: u64) -> Vec<u64> {
    let mut found = Vec::new();
    let mut at = record.open.get(&number).and_then(|step| step.parent);
    while let Some(parent) = at {
        found.push(parent);
        at = record.open.get(&parent).and_then(|step| step.parent);
    }
    found
}

/// What the room shows of a step's work.
enum Decision {
    /// Its line, the stops its work is owed, and the room facts collected off the lock.
    Settle {
        settled: Settled,
        owed: Vec<Stop>,
        facts: Box<StepFacts>,
    },
    /// Its work is now this.
    Work(Work),
    /// A `watch` step's newest false readings, stored without counting as advance progress.
    LastLook(BTreeMap<String, Option<String>>),
}

/// Read what the room shows of each step's work and settle, take up, or restart it using the
/// pre-listing snapshot `record`, dead starters `lost`, and launch listing `seen` captured at the
/// start of the round (R5).
fn observe(run: &Run<'_>, record: &Record, lost: &BTreeSet<u64>, seen: &[Seen]) -> Result<bool> {
    let mut decisions = Vec::new();
    for step in record.open.values() {
        let block = block_of(step);
        let decision = match (&step.work, block) {
            (Work::Starting { .. }, Some(BlockName::Agent | BlockName::Team))
                if lost.contains(&step.number) =>
            {
                launched(run, step, record.files, seen)
            }
            (Work::Starting { .. }, Some(BlockName::Shell)) if lost.contains(&step.number) => {
                Some(restart(step, record.files))
            }
            (Work::Launch { .. }, Some(BlockName::Agent | BlockName::Team)) => {
                match launched(run, step, record.files, seen) {
                    Some(Decision::Work(Work::Launch { .. })) => None,
                    decision => decision,
                }
            }
            (Work::Command { host, child, .. }, _) => {
                command(run, step, record.files, host, child.as_ref())
            }
            (Work::Watch, _) => watch(run, record, step),
            (Work::Sleep { until }, _) => (*until <= run.room.now()).then(|| Decision::Settle {
                settled: Settled::Result(Value::Null),
                owed: Vec::new(),
                facts: Box::default(),
            }),
            _ => None,
        };
        decisions.extend(decision.map(|decision| (step.clone(), decision)));
    }
    if decisions.is_empty() {
        return Ok(false);
    }
    let progressed = decisions
        .iter()
        .any(|(_, decision)| !matches!(decision, Decision::LastLook(_)));
    let now = run.room.now();
    run.publish(|on_disk, change| {
        if on_disk.ended.is_some() {
            return None;
        }
        let mut wrote = false;
        for (step, decision) in decisions {
            if on_disk.open.get(&step.number) == Some(&step) {
                if matches!(step.work, Work::Starting { .. })
                    && matches!(block_of(&step), Some(BlockName::Agent | BlockName::Team))
                {
                    record_start(change, step.number, step.attempt, now);
                }
                decide(change, &step, decision, now);
                wrote = true;
            }
        }
        wrote.then_some(())
    })?;
    Ok(progressed)
}

fn decide(change: &mut Change, step: &OpenStep, decision: Decision, now: Timestamp) {
    match decision {
        Decision::Settle {
            settled,
            owed,
            facts,
        } => {
            change.next.owed.extend(owed);
            change.settle_with(step.number, settled, now, *facts, None, Vec::new());
        }
        Decision::Work(work) => {
            if let Some(open) = change.next.open.get_mut(&step.number) {
                open.work = work;
            }
        }
        Decision::LastLook(readings) => {
            if let Some(open) = change.next.open.get_mut(&step.number) {
                open.last_look = Some(WatchLook { at: now, readings });
            }
        }
    }
}

/// What the launches under an agent or team step's pin show (R9, R10): alive, the launch to take
/// up; ended, its settlement; gone with no ending, a restart.
fn launched(run: &Run<'_>, step: &OpenStep, files: u32, seen: &[Seen]) -> Option<Decision> {
    let pin = pin(run, step);
    let mine: Vec<&Seen> = seen.iter().filter(|seen| seen.pin == pin).collect();
    let alive: Vec<String> = mine
        .iter()
        .filter(|seen| seen.alive)
        .map(|seen| seen.launch.clone())
        .collect();
    let handle = mine.iter().find_map(|seen| seen.handle.clone());
    if block_of(step) == Some(BlockName::Team) {
        let report = |message: String| {
            let stops = (!alive.is_empty()).then(|| Stop::Launches {
                launches: alive.clone(),
            });
            let facts = run.room.step_facts(BlockName::Team, &pin, false);
            Decision::Settle {
                settled: Settled::Result(to_value(&TeamResult { report: message })),
                owed: stops.into_iter().collect(),
                facts: Box::new(facts),
            }
        };
        if let Some(message) = run.room.board(&pin) {
            return Some(report(message));
        }
        if !alive.is_empty() {
            return Some(Decision::Work(Work::Launch {
                launches: mine.iter().map(|seen| seen.launch.clone()).collect(),
                handle,
            }));
        }
        if let Some(message) = run.room.board(&pin) {
            return Some(report(message));
        }
        if mine.iter().any(|seen| seen.ending.is_some()) {
            let facts = run.room.step_facts(BlockName::Team, &pin, false);
            let reason = "the team's seats ended and its board never read done";
            let mut fail = failure(step, Cause::Died, reason);
            fail.handle = fail
                .handle
                .or(handle)
                .or_else(|| facts.agent.as_ref().and_then(|agent| agent.handle.clone()));
            return Some(Decision::Settle {
                settled: failed(&fail),
                owed: Vec::new(),
                facts: Box::new(facts),
            });
        }
        return Some(restart_launch(
            run,
            BlockName::Team,
            &pin,
            step,
            files,
            handle,
        ));
    }
    if !alive.is_empty() {
        return Some(Decision::Work(Work::Launch {
            launches: alive,
            handle,
        }));
    }
    match mine.iter().find_map(|seen| seen.ending.as_ref()) {
        Some(ending) => {
            let facts = run.room.step_facts(BlockName::Agent, &pin, false);
            Some(Decision::Settle {
                settled: agent_ended(step, handle, ending),
                owed: Vec::new(),
                facts: Box::new(facts),
            })
        }
        None => Some(restart_launch(
            run,
            BlockName::Agent,
            &pin,
            step,
            files,
            handle,
        )),
    }
}

/// An agent's ending as its call's answer (R9).
fn agent_ended(step: &OpenStep, handle: Option<String>, ending: &LaunchEnding) -> Settled {
    let fail = |cause: Cause, reason: String| {
        let mut failure = failure(step, cause, reason);
        failure.handle = handle.clone();
        failed(&failure)
    };
    match ending {
        LaunchEnding::Completed { message, answer } => {
            let schema = step
                .object
                .get("schema")
                .is_some_and(|schema| !schema.is_null());
            match (schema, answer) {
                (true, Some(answer)) => Settled::Result(answer.clone()),
                (true, None) => fail(
                    Cause::Invalid,
                    "the agent ended without handing in the answer its schema asks for".to_owned(),
                ),
                (false, _) => Settled::Result(to_value(&AgentResult {
                    report: message.clone(),
                    handle: handle.clone().unwrap_or_default(),
                })),
            }
        }
        LaunchEnding::Failed(reason) => fail(Cause::Died, format!("the agent failed: {reason}")),
        LaunchEnding::Canceled(reason) => {
            fail(Cause::Died, format!("the agent was canceled: {reason}"))
        }
    }
}

/// A step whose work is gone with no ending: due again, or `died` after its last start (R6).
fn restart(step: &OpenStep, files: u32) -> Decision {
    if step.attempt - first_attempt(files) >= STARTS {
        let reason = format!("its work was gone with no ending after {STARTS} starts");
        return Decision::Settle {
            settled: failed(&failure(step, Cause::Died, reason)),
            owed: Vec::new(),
            facts: Box::default(),
        };
    }
    Decision::Work(Work::Due)
}

/// [`restart`] for an agent or team step, collecting its room facts before settling `died`.
fn restart_launch(
    run: &Run<'_>,
    block: BlockName,
    pin: &Pin,
    step: &OpenStep,
    files: u32,
    handle: Option<String>,
) -> Decision {
    if step.attempt - first_attempt(files) >= STARTS {
        let facts = run.room.step_facts(block, pin, false);
        let reason = format!("its work was gone with no ending after {STARTS} starts");
        let mut fail = failure(step, Cause::Died, reason);
        fail.handle = fail
            .handle
            .or(handle)
            .or_else(|| facts.agent.as_ref().and_then(|agent| agent.handle.clone()));
        return Decision::Settle {
            settled: failed(&fail),
            owed: Vec::new(),
            facts: Box::new(facts),
        };
    }
    Decision::Work(Work::Due)
}

/// R11: host and child dead with no line, a restart; a child alive without its host is killed
/// first, by its identity.
fn command(
    run: &Run<'_>,
    step: &OpenStep,
    files: u32,
    host: &Process,
    child: Option<&Process>,
) -> Option<Decision> {
    if run.room.alive(host) {
        return None;
    }
    if let Some(child) = child {
        // The group may outlive its leader, so the kill by identity goes out whether or not
        // the leader reads alive.
        if let Err(error) = run.room.kill(child, true) {
            tracing::warn!(%error, "killing a workflow command whose host died failed");
        }
        if run.room.alive(child) {
            return None;
        }
    }
    Some(restart(step, files))
}

/// R13: one look; true settles with its readings, and a changed false reading saves `last_look`.
fn watch(run: &Run<'_>, record: &Record, step: &OpenStep) -> Option<Decision> {
    let when = step.object.get("when").and_then(Value::as_str)?;
    let look = run.room.look(when, &record.place(step), step.opened);
    if look.truth == Some(true) {
        return Some(Decision::Settle {
            settled: Settled::Result(to_value(&WatchResult {
                readings: look.readings,
            })),
            owed: Vec::new(),
            facts: Box::default(),
        });
    }
    if look.truth == Some(false)
        && !look.readings.is_empty()
        && step.last_look.as_ref().map(|last| &last.readings) != Some(&look.readings)
    {
        return Some(Decision::LastLook(look.readings));
    }
    None
}

fn pin(run: &Run<'_>, step: &OpenStep) -> Pin {
    Pin {
        run: run.id.clone(),
        step: step.number,
        attempt: step.attempt,
    }
}

/// The `give_up` instant and `skip_capacity` of the nearest enclosing `workflow` call that
/// set one, else the run's.
fn enclosing(record: &Record, step: &OpenStep) -> (Option<Timestamp>, bool) {
    let calls: Vec<&Work> = ancestors(record, step.number)
        .into_iter()
        .filter_map(|number| record.open.get(&number).map(|step| &step.work))
        .collect();
    let give_up = calls
        .iter()
        .find_map(|work| match work {
            Work::Workflow { give_up, .. } => *give_up,
            _ => None,
        })
        .or(record.give_up);
    let skip = calls
        .iter()
        .find_map(|work| match work {
            Work::Workflow { skip_capacity, .. } => *skip_capacity,
            _ => None,
        })
        .unwrap_or(record.skip_capacity);
    (give_up, skip)
}

/// Start what may start, lowest number first.
fn begin(run: &Run<'_>) -> Result<bool> {
    let numbers: Vec<u64> = run.load()?.open.into_keys().collect();
    let mut moved = false;
    for number in numbers {
        let record = run.load()?;
        if record.ended.is_some() {
            break;
        }
        let Some(step) = record.open.get(&number) else {
            continue;
        };
        if !matches!(step.work, Work::Due | Work::Held { .. }) {
            continue;
        }
        moved |= match block_of(step) {
            Some(BlockName::Now) => now(run, step)?,
            Some(BlockName::Schedule) => schedule(run, &record, step)?,
            Some(BlockName::Shell) => start_command(run, &record, step)?,
            Some(BlockName::Agent | BlockName::Team) => start_launch(run, &record, step)?,
            Some(BlockName::Watch | BlockName::Workflow | BlockName::Sleep) | None => false,
        };
    }
    Ok(moved)
}

/// Settle `step` at `now` if the record still holds it as it was read.
fn settle_unchanged(
    run: &Run<'_>,
    step: &OpenStep,
    settled: Settled,
    now: Timestamp,
) -> Result<bool> {
    settle_unchanged_with(run, step, settled, now, false)
}

fn settle_unchanged_with(
    run: &Run<'_>,
    step: &OpenStep,
    settled: Settled,
    now: Timestamp,
    launch_refused: bool,
) -> Result<bool> {
    run.publish(|on_disk, change| {
        (on_disk.ended.is_none() && on_disk.open.get(&step.number) == Some(step)).then(|| {
            if launch_refused {
                change.settle_refused(step.number, settled, now);
            } else {
                change.settle(step.number, settled, now);
            }
        })
    })?;
    Ok(true)
}

/// R2: the room's time as epoch milliseconds.
fn now(run: &Run<'_>, step: &OpenStep) -> Result<bool> {
    let now = run.room.now();
    settle_unchanged(run, step, Settled::Result(json!(now.as_millisecond())), now)
}

fn sealed_owner_tier(
    run: &Run<'_>,
    files_gen: u32,
    key: &str,
) -> std::result::Result<WorkflowTier, String> {
    let dir = files::generation(&run.paths.home, files_gen).join(key);
    let sealed = crate::store::workflow_run::sealed(&dir)
        .map_err(|error| format!("reading sealed workflow `{key}`: {error:#}"))?
        .ok_or_else(|| format!("sealed workflow `{key}` has no sealed record"))?;
    Ok(match sealed.tier {
        Some(WorkflowTier::Repo) => WorkflowTier::Repo,
        Some(WorkflowTier::Machine) => WorkflowTier::Machine,
        Some(WorkflowTier::Doorway) | None => {
            if sealed.sealed_root.is_some() {
                WorkflowTier::Repo
            } else {
                WorkflowTier::Machine
            }
        }
    })
}

fn owner(
    run: &Run<'_>,
    record: &Record,
    step: &OpenStep,
) -> std::result::Result<StepScope, String> {
    let mut via_path = false;
    for number in ancestors(record, step.number) {
        let Some(call) = record.open.get(&number) else {
            return Ok(StepScope::Doorway);
        };
        if let Some(name) = call.object.get("name").and_then(Value::as_str) {
            let tier = sealed_owner_tier(run, record.files, &number.to_string())?;
            return Ok(if via_path {
                StepScope::PathUnder {
                    name: name.to_owned(),
                    tier,
                }
            } else {
                StepScope::Workflow {
                    name: name.to_owned(),
                    tier,
                }
            });
        }
        if call.object.get("script").and_then(Value::as_str).is_some() {
            continue;
        }
        if call.object.get("path").and_then(Value::as_str).is_some() {
            via_path = true;
            continue;
        }
        return Err(format!(
            "enclosing workflow call {number} uses the old call shape without `name`, `path`, or \
             `script`; update the script to pass `name`, `path`, or `script`"
        ));
    }
    Ok(match &record.origin {
        Origin::Name(name) => {
            let tier = sealed_owner_tier(run, record.files, "root")?;
            if via_path {
                StepScope::PathUnder {
                    name: name.clone(),
                    tier,
                }
            } else {
                StepScope::Workflow {
                    name: name.clone(),
                    tier,
                }
            }
        }
        Origin::Path(_) | Origin::Script(_) => StepScope::Doorway,
    })
}

/// R2: a booking, under the call's name, so a booking again replaces it.
fn schedule(run: &Run<'_>, record: &Record, step: &OpenStep) -> Result<bool> {
    let base = record.base(step);
    let settled = match owner(run, record, step)
        .and_then(|scope| run.room.book(run.id, &step.object, &base, &scope))
    {
        Ok(id) => Settled::Result(to_value(&ScheduleResult { id })),
        Err(reason) => failed(&failure(step, Cause::Invalid, reason)),
    };
    settle_unchanged(run, step, settled, run.room.now())
}

/// R15 and R8: the launch cap, the run's parallel cap, and the room's `admit`, then the start
/// published with its starter before the launch.
fn start_launch(run: &Run<'_>, record: &Record, step: &OpenStep) -> Result<bool> {
    let number = step.number;
    let now = run.room.now();
    if expired(record, step, now) {
        return Ok(true);
    }
    if record.launches >= record.bounds.launches {
        let cap = record.bounds.launches;
        let reason = format!("call {number} would launch past the run's launch cap of {cap}");
        let failure = run_failure(Cause::Launches, reason.clone(), Some(number));
        run.publish(|on_disk, change| {
            (on_disk.ended.is_none() && on_disk.open.get(&number) == Some(step)).then(|| {
                change.end(
                    Ending::Failed {
                        reason,
                        step: Some(number),
                        failure: Some(to_value(&failure)),
                        launch_refused: false,
                    },
                    now,
                );
            })
        })?;
        return Ok(true);
    }
    if holding(record) >= record.bounds.parallel {
        return hold(run, step, Hold::Parallel, now);
    }
    let (give_up, skip) = enclosing(record, step);
    // Some: this is a launch step (`begin` matched its block).
    let block = block_of(step).expect("a launch step names its block");
    let base = record.base(step);
    let scope = match owner(run, record, step) {
        Ok(scope) => scope,
        Err(reason) => {
            let settled = failed(&failure(step, Cause::Invalid, reason));
            return settle_unchanged(run, step, settled, now);
        }
    };
    match run.room.admit() {
        Admit::Go => {}
        Admit::PolicyRefused(reason) => {
            let settled = failed(&failure(step, Cause::Invalid, reason));
            return settle_unchanged_with(run, step, settled, now, true);
        }
    }
    let me = run.room.me();
    let attempt = step.attempt + 1;
    let mut stopping = false;
    let started = run.publish(|on_disk, change| {
        let fits = on_disk.launches < on_disk.bounds.launches
            && holding(on_disk) < on_disk.bounds.parallel;
        // A stop of launches still owed, a settled team's seats among them, lands first.
        stopping = on_disk
            .owed
            .iter()
            .any(|stop| matches!(stop, Stop::Launches { .. }));
        if on_disk.ended.is_some() || on_disk.open.get(&number) != Some(step) || !fits || stopping {
            return None;
        }
        starting(change, number, attempt, &me);
        change.next.launches += 1;
        Some(())
    })?;
    if started.is_none() {
        // A step held back for a stop moved nothing, so a stop that keeps failing ends the
        // advance instead of spinning it.
        return Ok(!stopping);
    }
    let pin = Pin {
        run: run.id.clone(),
        step: number,
        attempt,
    };
    let starting = Work::Starting { starter: me };
    let mine = |on_disk: &Record| {
        on_disk.ended.is_none()
            && on_disk
                .open
                .get(&number)
                .is_some_and(|open| open.attempt == attempt && open.work == starting)
    };
    let prior_hold = match &step.work {
        Work::Held { hold, .. } => Some(hold),
        _ => None,
    };
    match run
        .room
        .launch(block, &step.object, &base, &pin, skip, &scope, prior_hold)
    {
        Launched::Held { reason, kind, key } => {
            let restored = run.publish(|on_disk, change| {
                mine(on_disk).then(|| {
                    change.unseen = true;
                    change.next.launches = change.next.launches.saturating_sub(1);
                    change.next.open.insert(number, step.clone());
                })
            })?;
            if restored.is_none() {
                return Ok(true);
            }
            return room_hold(run, step, reason, kind, key, give_up, run.room.now());
        }
        Launched::Started { launches, handle } => {
            let kept = run.publish(|on_disk, change| {
                mine(on_disk).then(|| {
                    record_start(change, number, attempt, now);
                    decide(
                        change,
                        &on_disk.open[&number],
                        Decision::Work(Work::Launch {
                            launches: launches.clone(),
                            handle,
                        }),
                        now,
                    );
                })
            })?;
            if kept.is_none()
                && let Err(error) = run.room.stop_launches(&launches)
            {
                tracing::warn!(%error, "stopping a late workflow launch failed");
            }
        }
        Launched::Refused(reason) => {
            run.publish(|on_disk, change| {
                mine(on_disk).then(|| {
                    record_start(change, number, attempt, now);
                    let open = &on_disk.open[&number];
                    change.settle(number, failed(&failure(open, Cause::Invalid, reason)), now);
                })
            })?;
        }
        Launched::PolicyRefused(reason) => {
            run.publish(|on_disk, change| {
                mine(on_disk).then(|| {
                    record_start(change, number, attempt, now);
                    let open = &on_disk.open[&number];
                    change.settle_refused(
                        number,
                        failed(&failure(open, Cause::Invalid, reason)),
                        now,
                    );
                })
            })?;
        }
        Launched::Unknown(error) => {
            tracing::warn!(%error, "a workflow launch's outcome is unknown");
            let seen = match run.room.launches(run.id) {
                Ok(seen) => seen,
                Err(error) => {
                    // Nothing shows what the launch did, so this live starter hands it back.
                    run.publish(|on_disk, change| {
                        mine(on_disk).then(|| {
                            record_start(change, number, attempt, now);
                            let open = &on_disk.open[&number];
                            decide(change, open, restart(open, on_disk.files), now);
                        })
                    })?;
                    return Err(error);
                }
            };
            let current = run.load()?;
            if mine(&current)
                && let Some(open) = current.open.get(&number)
                && let Some(decision) = launched(run, open, current.files, &seen)
            {
                run.publish(|on_disk, change| {
                    if !mine(on_disk) {
                        return None;
                    }
                    record_start(change, number, attempt, now);
                    decide(change, &on_disk.open[&number], decision, now);
                    Some(())
                })?;
            }
        }
    }
    Ok(true)
}

/// Whether `step`, a `workflow` call it runs under, or the run is past an unpaused expiry: the
/// next round's `expire` settles it, so no cap or start reads it first.
fn expired(record: &Record, step: &OpenStep, now: Timestamp) -> bool {
    let active = |expires: Option<Timestamp>, paused: Option<Paused>| {
        paused.is_none().then_some(expires).flatten()
    };
    let calls = ancestors(record, step.number)
        .into_iter()
        .filter_map(|number| {
            let call = record.open.get(&number)?;
            active(call.expires, call.paused)
        });
    active(step.expires, step.paused)
        .into_iter()
        .chain(calls)
        .chain(active(record.bounds.expires, record.bounds.paused))
        .any(|at| at <= now)
}

/// How many of the run's agent and team steps hold a launch.
fn holding(record: &Record) -> u32 {
    let count = record
        .open
        .values()
        .filter(|step| matches!(block_of(step), Some(BlockName::Agent | BlockName::Team)))
        .filter(|step| matches!(step.work, Work::Starting { .. } | Work::Launch { .. }))
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn room_hold(
    run: &Run<'_>,
    step: &OpenStep,
    reason: String,
    kind: Option<crate::ids::HoldKind>,
    key: Option<String>,
    give_up: Option<Timestamp>,
    now: Timestamp,
) -> Result<bool> {
    if give_up.is_some_and(|at| at <= now) {
        let reason = format!("the room held the launch past its give_up: {reason}");
        let settled = failed(&failure(step, Cause::Capacity, reason));
        return settle_unchanged(run, step, settled, now);
    }
    hold(run, step, Hold::Room { reason, kind, key }, now)
}

/// Hold `step` by `hold`, publishing only a change.
fn hold(run: &Run<'_>, step: &OpenStep, hold: Hold, now: Timestamp) -> Result<bool> {
    let is_middleware_hold = matches!(hold, Hold::Room { key: Some(_), .. });
    let (since, progress) = match (&step.work, &hold) {
        (Work::Held { hold: current, .. }, _) if *current == hold => return Ok(false),
        (
            Work::Held {
                since,
                hold:
                    Hold::Room {
                        kind: current_kind,
                        key: Some(current_key),
                        ..
                    },
            },
            Hold::Room {
                kind: next_kind,
                key: Some(next_key),
                ..
            },
        ) if current_kind == next_kind && current_key == next_key => (*since, false),
        _ => (now, !is_middleware_hold),
    };
    let published = run.publish(|on_disk, change| {
        if on_disk.ended.is_some() || on_disk.open.get(&step.number) != Some(step) {
            return None;
        }
        let open = change.next.open.get_mut(&step.number)?;
        open.work = Work::Held { since, hold };
        Some(())
    })?;
    Ok(progress && published.is_some())
}

fn starting(change: &mut Change, number: u64, attempt: u32, me: &Process) {
    if let Some(open) = change.next.open.get_mut(&number) {
        open.attempt = attempt;
        open.work = Work::Starting {
            starter: me.clone(),
        };
    }
}

fn record_start(change: &mut Change, number: u64, attempt: u32, at: Timestamp) {
    change.entries.push(Entry {
        at,
        event: Event::Start {
            step: number,
            attempt,
        },
    });
}

/// R11 and R12: the start published, `context.json` written, the host started, and its
/// identity published.
fn start_command(run: &Run<'_>, record: &Record, step: &OpenStep) -> Result<bool> {
    let number = step.number;
    let now = run.room.now();
    if expired(record, step, now) {
        return Ok(true);
    }
    let me = run.room.me();
    let attempt = step.attempt + 1;
    let started = run.publish(|on_disk, change| {
        (on_disk.ended.is_none() && on_disk.open.get(&number) == Some(step)).then(|| {
            starting(change, number, attempt, &me);
            record_start(change, number, attempt, now);
        })
    })?;
    if started.is_none() {
        return Ok(true);
    }
    let starting = Work::Starting { starter: me };
    let mine = |on_disk: &Record| {
        on_disk
            .open
            .get(&number)
            .filter(|open| {
                on_disk.ended.is_none() && open.attempt == attempt && open.work == starting
            })
            .cloned()
    };
    let dir = run.paths.step(number);
    let shared = run.paths.shared();
    let args = match step.parent {
        Some(parent) => record
            .open
            .get(&parent)
            .and_then(|call| call.object.get("args").cloned()),
        None => record.args.clone(),
    };
    let context = json!({
        "run": run.id.as_str(),
        "step": number,
        "args": args.unwrap_or(Value::Null),
        "input": step.object.get("input").cloned().unwrap_or(Value::Null),
    });
    let written = crate::disk::atomic::create_dir_all_mode(&dir, 0o700)
        .and_then(|()| crate::disk::atomic::create_dir_all_mode(&shared, 0o700))
        .and_then(|()| {
            crate::disk::atomic::write_temp_then_rename(&dir.join("context.json"), &context)
        });
    if let Err(error) = written {
        // No host will claim the step, so this live starter hands it back.
        run.publish(|on_disk, change| {
            let open = mine(on_disk)?;
            decide(change, &open, restart(&open, on_disk.files), now);
            Some(())
        })?;
        return Err(error.into());
    }
    let pin = Pin {
        run: run.id.clone(),
        step: number,
        attempt,
    };
    let host = run.room.start_host(&pin);
    let published = run.publish(|on_disk, change| {
        let open = mine(on_disk)?;
        let work = match &host {
            Ok(host) => Decision::Work(Work::Command {
                host: host.clone(),
                child: None,
                dir: dir.clone(),
                files: files::copy_of(&run.paths.home, on_disk.files, open.parent),
            }),
            Err(_) => restart(&open, on_disk.files),
        };
        decide(change, &open, work, now);
        Some(())
    })?;
    match host {
        Ok(host) if published.is_none() && unclaimed(run, number, attempt)? => {
            if let Err(error) = run.room.kill(&host, false) {
                tracing::warn!(%error, "stopping a late workflow command host failed");
            }
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "starting a workflow command host failed"),
    }
    Ok(true)
}

/// Whether step `number` is still unclaimed at `attempt`: a host that claimed it, which a step
/// settled or moved past the attempt shows too, is left alone.
fn unclaimed(run: &Run<'_>, number: u64, attempt: u32) -> Result<bool> {
    Ok(run
        .load()?
        .open
        .get(&number)
        .is_some_and(|open| open.attempt == attempt && matches!(open.work, Work::Starting { .. })))
}
