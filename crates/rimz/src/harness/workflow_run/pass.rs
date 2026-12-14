//! A script pass: one replay of the run's script over its log, applied in one publish (R1), and
//! the end it reaches (R3); and the lines a resume keeps (R19).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Result, anyhow};
use jiff::Timestamp;
use serde_json::Value;

use super::{Change, Run, files, to_value};
use crate::harness::block::{BlockName, Cause, Failure, summary};
use crate::harness::workflow_script::{
    Call, Caps, End, Line, Log, Outcome, Pass, Progress, Replay, first_to_run, replay,
};
use crate::store::workflow_run::{
    self as store, AnswerLine, DroppedStep, Ending, Entry, Event, OpenStep, Record, Settled, Work,
};

/// The lines a resume carries into the next log generation: answers and display calls.
pub(super) struct Kept {
    pub answers: Vec<AnswerLine>,
    pub calls: Vec<AnswerLine>,
}

/// Read the display call log for `record`, treating a read error as an empty log with a warning
/// so an unreadable display file never stops a run from advancing or resuming.
fn read_display_calls(
    paths: &crate::disk::paths::WorkflowRunPaths,
    record: &Record,
) -> Vec<AnswerLine> {
    match store::display_calls(paths, record) {
        Ok(calls) => calls,
        Err(error) => {
            tracing::warn!(
                run = %record.id,
                %error,
                "ignoring unreadable workflow display call log"
            );
            Vec::new()
        }
    }
}

/// Run a pass when the log holds a line the last one did not cover, or before the first; true
/// when it published, or found the record moved and owes another round.
pub(super) fn pass(run: &Run<'_>) -> Result<bool> {
    let record = run.load()?;
    if record.ended.is_some() || record.covered >= Some(record.log.lines) {
        return Ok(false);
    }
    let now = run.room.now();
    let zone = run.room.zone();
    let moved = |on_disk: &Record| {
        on_disk.log != record.log
            || on_disk.display_log != record.display_log
            || on_disk.files != record.files
            || on_disk.covered != record.covered
    };
    let at = files::generation(&run.paths.home, record.files);
    let read = store::answers(&run.paths, &record)
        .map_err(anyhow::Error::from)
        .and_then(|lines| {
            let replayed = replay_over(run, &record, &at, &lines, record.covered)?;
            Ok((lines, replayed))
        });
    let (lines, replayed) = match read {
        Ok(read) => read,
        // A resume removed the log or the copy this pass read the record for.
        Err(_) if moved(&run.load()?) => return Ok(true),
        Err(error) => return Err(error),
    };
    let calls = read_display_calls(&run.paths, &record);
    let mut existing_display: BTreeMap<u64, &AnswerLine> = BTreeMap::new();
    for line in &calls {
        existing_display.insert(line.number, line);
    }
    run.publish(|on_disk, change| {
        if on_disk.ended.is_some() || moved(on_disk) {
            return None;
        }
        apply(change, replayed, &lines, &existing_display, now, &zone);
        Some(())
    })?;
    Ok(true)
}

/// The replay of `record`'s script in the files generation directory `at` over `lines`: an
/// error when a copy could not be read, else the replay or the sentence of a script that does not
/// load.
fn replay_over(
    run: &Run<'_>,
    record: &Record,
    at: &Path,
    lines: &[AnswerLine],
    covered: Option<usize>,
) -> Result<std::result::Result<Replay, String>> {
    let log = Log::Recorded(recorded(lines)?);
    replay_logged(run, record, at, &log, covered)
}

fn replay_logged(
    run: &Run<'_>,
    record: &Record,
    at: &Path,
    log: &Log,
    covered: Option<usize>,
) -> Result<std::result::Result<Replay, String>> {
    let root = files::root(at)?;
    let (reader, broken) = files::reader(at, &record.checkout, run.room);
    let open = open_steps(&record.open)?;
    let replayed = replay(&Pass {
        name: "workflow.js",
        text: &root.text,
        args: record.args.as_ref(),
        log,
        caps: Caps::PASS,
        dir: root.dir.as_deref(),
        reader: Some(reader),
        covered,
        steps: Some(record.bounds.steps),
        open: Some(&open),
    });
    if let Some(error) = broken.borrow_mut().take() {
        return Err(error.context("reading a called workflow's script"));
    }
    Ok(replayed)
}

fn open_steps(open: &BTreeMap<u64, OpenStep>) -> Result<BTreeMap<u64, (BlockName, String)>> {
    open.iter()
        .map(|(&number, step)| {
            let block = serde_json::from_value(Value::String(step.block.clone()))?;
            Ok((number, (block, step.digest.clone())))
        })
        .collect()
}

fn recorded(lines: &[AnswerLine]) -> Result<Vec<Line>> {
    lines
        .iter()
        .map(|line| {
            let block = serde_json::from_value(Value::String(line.block.clone()))?;
            let outcome = match &line.settled {
                Settled::Result(value) => Outcome::Result(value.clone()),
                Settled::Failure(value) => Outcome::Failure(serde_json::from_value(value.clone())?),
            };
            Ok(Line {
                number: line.number,
                block,
                digest: line.digest.clone(),
                outcome,
            })
        })
        .collect()
}

/// R1 and R3: the open map gains every call the replay left open that the record does not hold
/// and loses every step that is no longer open, a step under a settled `workflow` call included,
/// its work owed its stop; the journal gains the marks not replayed; the covered count becomes the
/// log's line count; an end of the script ends the run.
fn apply(
    change: &mut Change,
    replayed: std::result::Result<Replay, String>,
    lines: &[AnswerLine],
    existing_display: &BTreeMap<u64, &AnswerLine>,
    now: Timestamp,
    zone: &jiff::tz::TimeZone,
) {
    let first = change.next.covered.is_none();
    change.next.covered = Some(lines.len());
    let replay = match replayed {
        Ok(replay) => replay,
        Err(error) => {
            let reason = match first {
                true => format!("the workflow's script does not load: {error}"),
                false => format!("the script no longer loads: {error}"),
            };
            let failure = run_failure(Cause::Invalid, reason.clone(), None);
            change.end(
                Ending::Failed {
                    reason,
                    step: None,
                    failure: Some(to_value(&failure)),
                    launch_refused: false,
                },
                now,
            );
            return;
        }
    };
    for mark in replay.marks.iter().filter(|mark| !mark.replayed) {
        let event = match &mark.progress {
            Progress::Phase(title) => Event::Phase {
                after: mark.after,
                title: title.to_string(),
            },
            Progress::Log(text) => Event::Log {
                after: mark.after,
                text: text.clone(),
            },
        };
        change.entries.push(Entry { at: now, event });
    }
    let open = still_open(&replay, lines);
    let gone: Vec<u64> = change
        .next
        .open
        .keys()
        .filter(|number| !open.contains(number))
        .copied()
        .collect();
    let mut removed_open: BTreeMap<u64, OpenStep> = BTreeMap::new();
    for number in gone {
        if let Some(step) = change.next.open.remove(&number) {
            change.owe(&step.work);
            removed_open.insert(number, step);
        }
    }
    record_settled_calls(change, &replay, lines, existing_display, &removed_open, now);
    let files = change.next.files;
    for call in replay
        .calls
        .iter()
        .filter(|call| open.contains(&call.number))
    {
        change
            .next
            .open
            .entry(call.number)
            .or_insert_with(|| opened(call, files, now, zone));
    }
    match replay.end {
        End::Pending => {}
        End::Returned(result) => change.end(Ending::Done { result }, now),
        End::Failed(failure) => {
            let launch_refused = failure.cause == Cause::Invalid
                && failure.step.is_some_and(|step| {
                    lines
                        .iter()
                        .any(|line| line.number == step && line.launch_refused)
                });
            change.end(
                Ending::Failed {
                    reason: failure.reason.clone(),
                    step: failure.step,
                    failure: Some(to_value(&failure)),
                    launch_refused,
                },
                now,
            );
        }
        End::Threw(reason) => change.end(
            Ending::Failed {
                reason,
                step: None,
                failure: None,
                launch_refused: false,
            },
            now,
        ),
    }
}

fn call_at(calls: &[Call], number: u64) -> Option<&Call> {
    let index = usize::try_from(number.checked_sub(1)?).ok()?;
    calls.get(index).filter(|call| call.number == number)
}

/// Keep only the dropped-step entries that `replay`'s engine itself moved when `call_number`
/// closed with the same `block`, refreshing each surviving entry's `summary` from `replay.calls`.
fn filter_dropped(dropped: &[DroppedStep], call_number: u64, replay: &Replay) -> Vec<DroppedStep> {
    if dropped.is_empty() {
        return Vec::new();
    }
    let Some(moved) = replay.dropped.get(&call_number) else {
        return Vec::new();
    };
    dropped
        .iter()
        .filter_map(|step| {
            if !moved.contains(&step.number) {
                return None;
            }
            let call = call_at(&replay.calls, step.number)?;
            if call.block.as_str() != step.block {
                return None;
            }
            Some(DroppedStep {
                number: step.number,
                block: step.block.clone(),
                summary: summary(call.block, &call.object),
            })
        })
        .collect()
}

/// Record newly settled `workflow` calls, and replacements for any whose replayed outcome,
/// metadata, or filtered `dropped` list differs from the stored display row, into `change.calls`
/// (the display log). Open steps removed with a closing call are attributed from `replay.dropped`
/// (each closing call owns what the engine dropped at its close); otherwise an earlier row's
/// `dropped` list is carried over only after filtering it against `replay`, and an earlier row's
/// `opened` is reused only when the digests match.
fn record_settled_calls(
    change: &mut Change,
    replay: &Replay,
    lines: &[AnswerLine],
    existing_display: &BTreeMap<u64, &AnswerLine>,
    removed_open: &BTreeMap<u64, OpenStep>,
    now: Timestamp,
) {
    let answered: BTreeSet<u64> = lines.iter().map(|line| line.number).collect();
    let mut to_write: Vec<(&Call, Settled, Vec<DroppedStep>)> = Vec::new();
    for (number, end) in &replay.called {
        if answered.contains(number) {
            continue;
        }
        let Some(call) = call_at(&replay.calls, *number) else {
            continue;
        };
        let settled = match end {
            End::Pending => continue,
            End::Returned(value) => Settled::Result(value.clone()),
            End::Failed(failure) => Settled::Failure(to_value(failure)),
            End::Threw(reason) => Settled::Failure(serde_json::json!({
                "block": BlockName::Workflow.as_str(),
                "step": number,
                "reason": reason,
            })),
        };
        let carried_dropped = existing_display
            .get(number)
            .filter(|prev| prev.digest == call.digest)
            .map(|prev| filter_dropped(&prev.dropped, *number, replay))
            .unwrap_or_default();
        let unchanged = existing_display.get(number).is_some_and(|prev| {
            prev.settled == settled
                && prev.digest == call.digest
                && prev.parent == call.parent
                && prev.phase.as_deref() == call.phase.as_deref()
                && prev.dropped == carried_dropped
        });
        if unchanged {
            continue;
        }
        to_write.push((call, settled, carried_dropped));
    }
    if to_write.is_empty() {
        return;
    }
    for (call, settled, carried_dropped) in to_write {
        let number = call.number;
        let opened_at = removed_open
            .get(&number)
            .map(|step| step.opened)
            .or_else(|| {
                existing_display
                    .get(&number)
                    .filter(|prev| prev.digest == call.digest)
                    .and_then(|prev| prev.opened)
            })
            .unwrap_or(now);
        let fresh_dropped: Vec<DroppedStep> = replay
            .dropped
            .get(&number)
            .into_iter()
            .flatten()
            .filter(|dropped_num| !answered.contains(dropped_num))
            .filter_map(|dropped_num| removed_open.get(dropped_num))
            .map(|step| DroppedStep {
                number: step.number,
                block: step.block.clone(),
                summary: step.summary.clone(),
            })
            .collect();
        let dropped = if !fresh_dropped.is_empty() {
            fresh_dropped
        } else {
            carried_dropped
        };
        change.calls.push(AnswerLine {
            number,
            parent: call.parent,
            block: call.block.as_str().to_owned(),
            digest: call.digest.clone(),
            phase: call.phase.as_deref().map(str::to_owned),
            summary: summary(call.block, &call.object),
            opened: Some(opened_at),
            at: now,
            input: Some(call.object.clone()),
            attempts: None,
            agent: None,
            seats: Vec::new(),
            board: None,
            at_timeout: None,
            last_look: None,
            dropped,
            launch_refused: false,
            settled,
        });
    }
}

/// The replay's open calls the log does not answer and no settled `workflow` call holds.
fn still_open(replay: &Replay, lines: &[AnswerLine]) -> BTreeSet<u64> {
    let parents: BTreeMap<u64, Option<u64>> = replay
        .calls
        .iter()
        .map(|call| (call.number, call.parent))
        .collect();
    let settled: BTreeSet<u64> = replay
        .calls
        .iter()
        .filter(|call| call.block == BlockName::Workflow && !replay.open.contains(&call.number))
        .map(|call| call.number)
        .collect();
    let under_settled = |number: u64| {
        let mut at = parents.get(&number).copied().flatten();
        while let Some(parent) = at {
            if settled.contains(&parent) {
                return true;
            }
            at = parents.get(&parent).copied().flatten();
        }
        false
    };
    replay
        .open
        .iter()
        .copied()
        .filter(|number| !under_settled(*number))
        .filter(|number| !lines.iter().any(|line| line.number == *number))
        .collect()
}

/// A step for `call`, opened now: its expiry set from its `timeout` (moved later if paused for a
/// user wait), and a `workflow` call's `give_up` resolved once.
fn opened(call: &Call, files: u32, now: Timestamp, zone: &jiff::tz::TimeZone) -> OpenStep {
    let field = |key: &str| call.object.get(key).and_then(Value::as_str);
    let expires = field("timeout")
        .and_then(|raw| super::duration(raw).ok())
        .and_then(|timeout| now.checked_add(timeout).ok());
    let work = match call.block {
        BlockName::Watch => Work::Watch,
        BlockName::Sleep => {
            let until = field("for")
                .and_then(|raw| super::duration(raw).ok())
                .and_then(|delay| now.checked_add(delay).ok())
                .unwrap_or(now);
            Work::Sleep { until }
        }
        BlockName::Workflow => Work::Workflow {
            give_up: field("give_up").and_then(|raw| super::resolve_when(raw, now, zone).ok()),
            skip_capacity: call.object.get("skip_capacity").and_then(Value::as_bool),
        },
        BlockName::Agent
        | BlockName::Team
        | BlockName::Shell
        | BlockName::Schedule
        | BlockName::Now => Work::Due,
    };
    OpenStep {
        number: call.number,
        parent: call.parent,
        block: call.block.as_str().to_owned(),
        object: call.object.clone(),
        digest: call.digest.clone(),
        phase: call.phase.as_deref().map(str::to_owned),
        summary: summary(call.block, &call.object),
        opened: now,
        attempt: super::first_attempt(files),
        expires,
        paused: None,
        work,
        last_look: None,
    }
}

/// A failure of the run that no call carries.
pub(super) fn run_failure(cause: Cause, reason: String, step: Option<u64>) -> Failure {
    Failure {
        block: None,
        cause,
        reason,
        step,
        code: None,
        stdout: None,
        output: None,
        handle: None,
    }
}

/// R19: the lines a resume of `record` keeps over the files generation it seals at `at`, those
/// numbered below the first call to run less the timeout line of each `workflow` call it was made
/// under and any answer line for a `workflow` call whose body settled without reading it; none
/// when every call keeps its answer and display rows are unchanged. The copies its replay sealed
/// at or past that call are removed: those numbers belong to the calls the resumed run makes
/// there.
pub(super) fn kept_lines(run: &Run<'_>, record: &Record, at: &Path) -> Result<Option<Kept>> {
    let lines = store::answers(&run.paths, record)?;
    let display_calls = read_display_calls(&run.paths, record);
    let mut latest_display: BTreeMap<u64, AnswerLine> = BTreeMap::new();
    for line in display_calls {
        latest_display.insert(line.number, line);
    }
    let open_at_end = record
        .ended
        .as_ref()
        .map(|ended| ended.open.clone())
        .unwrap_or_default();
    let log = Log::Recorded(recorded(&lines)?);
    let loads = |error: String| anyhow!("the workflow's script does not load: {error}");
    let replayed = replay_logged(run, record, at, &log, None)?.map_err(loads)?;
    fn settled_digests(replay: &Replay) -> BTreeMap<u64, &str> {
        replay
            .called
            .iter()
            .filter(|(_, end)| !matches!(end, End::Pending))
            .filter_map(|(number, _)| {
                call_at(&replay.calls, *number).map(|call| (*number, call.digest.as_str()))
            })
            .collect()
    }
    let Some(first) = first_to_run(&replayed, &log, &open_at_end) else {
        let settled = settled_digests(&replayed);
        let mut changed = false;
        let mut answers = Vec::with_capacity(lines.len());
        for (index, mut line) in lines.into_iter().enumerate() {
            if index >= replayed.used && settled.contains_key(&line.number) {
                changed = true;
                continue;
            }
            let filtered = filter_dropped(&line.dropped, line.number, &replayed);
            if filtered != line.dropped {
                changed = true;
                line.dropped = filtered;
            }
            answers.push(line);
        }
        let mut calls = Vec::new();
        for mut line in latest_display.into_values() {
            if settled.get(&line.number) != Some(&line.digest.as_str()) {
                changed = true;
                continue;
            }
            let filtered = filter_dropped(&line.dropped, line.number, &replayed);
            if filtered != line.dropped {
                changed = true;
                line.dropped = filtered;
            }
            calls.push(line);
        }
        if changed {
            return Ok(Some(Kept { answers, calls }));
        }
        return Ok(None);
    };
    let settled_before_cut: BTreeSet<u64> = settled_digests(&replayed).into_keys().collect();
    let replayed_used = replayed.used;
    let calls = replayed.calls;
    let parent = |number: u64| call_at(&calls, number).and_then(|call| call.parent);
    let mut under = BTreeSet::new();
    let mut ancestor = parent(first);
    while let Some(number) = ancestor {
        under.insert(number);
        ancestor = parent(number);
    }
    for entry in std::fs::read_dir(at)? {
        let entry = entry?;
        let past = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u64>().ok())
            .is_some_and(|number| number >= first);
        if past {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    let keep = |line: &AnswerLine| line.number < first && !under.contains(&line.number);
    let mut kept_answers: Vec<AnswerLine> = lines
        .into_iter()
        .enumerate()
        .filter(|(index, line)| {
            keep(line) && !(*index >= replayed_used && settled_before_cut.contains(&line.number))
        })
        .map(|(_, line)| line)
        .collect();
    let candidate_display: Vec<AnswerLine> = latest_display.into_values().filter(keep).collect();
    let need_kept_replay = !candidate_display.is_empty()
        || kept_answers
            .iter()
            .any(|line| !line.dropped.is_empty() || line.block == BlockName::Workflow.as_str());
    let kept_calls = if !need_kept_replay {
        Vec::new()
    } else {
        // Replay over the kept answers alone, as the resumed run will: the copies past the cut are
        // gone, so each call it makes there seals its own. Drop any kept `workflow` answer line
        // whose call settled without reading it, then keep a display row only if the resumed
        // script still settles a call with the same digest at that number, and filter every kept
        // answer or display row's `dropped` list against the calls that replay's engine itself
        // dropped when the row's call closed.
        let replayed_kept = loop {
            let kept_log = Log::Recorded(recorded(&kept_answers)?);
            let replay = replay_logged(run, record, at, &kept_log, None)?.map_err(loads)?;
            let settled = settled_digests(&replay);
            let before = kept_answers.len();
            let mut index = 0usize;
            kept_answers.retain(|line| {
                let keep_line = !(index >= replay.used && settled.contains_key(&line.number));
                index += 1;
                keep_line
            });
            if kept_answers.len() == before {
                break replay;
            }
        };
        for line in &mut kept_answers {
            line.dropped = filter_dropped(&line.dropped, line.number, &replayed_kept);
        }
        let settled_in_kept = settled_digests(&replayed_kept);
        candidate_display
            .into_iter()
            .filter(|line| settled_in_kept.get(&line.number) == Some(&line.digest.as_str()))
            .map(|mut line| {
                line.dropped = filter_dropped(&line.dropped, line.number, &replayed_kept);
                line
            })
            .collect()
    };
    Ok(Some(Kept {
        answers: kept_answers,
        calls: kept_calls,
    }))
}
