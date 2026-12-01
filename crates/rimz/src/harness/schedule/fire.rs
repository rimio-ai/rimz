//! Elder-owned loop task firing.
//!
//! The room host keeps time while a room is open; the opt-in OS
//! timer runs the same scheduler for roots without one. Durable state arms tasks
//! on first sight and records each fire before spawning the detached
//! `rimz loop run <name>` helper, so a hot tick does not spawn the same
//! occurrence twice.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use jiff::{Timestamp, ZonedDateTime};

use super::{
    Trigger,
    arming::{self, ArmState, Arming},
    catalog::{LoadedTask, TaskCatalog},
    run_log::{self, LoopRunMode, LoopRunRecord, LoopRunResult},
    task_record::{self, TaskRecords},
};
use crate::RuntimePaths;
use crate::disk::atomic::write_temp_then_rename_cache;
use crate::disk::paths::{StatePaths, logs_dir};
use crate::harness::signal::{Signal, WatchVerdict};
use crate::harness::when::{self, CiSource, ConditionEvidence, Verdict, WhenState};
use crate::ids::WorkspaceId;
use crate::workspace::record;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Arm,
    Fire,
    WatchLost,
    /// A self watch past its `expires` unmet: one timed-out wake, which retires the row.
    Expire,
}

pub(super) const WATCH_LOST_GRACE_SECS: i64 = 30;
pub(super) const RESIDENT_RETRY_SECS: i64 = 5 * 60;
/// How long a stamped `fire-at` row's runner, or a fired one-shot condition's,
/// may hold no lock and record nothing before the pass dispatches the row again.
const FIRE_AT_RETRY_SECS: i64 = 5 * 60;
const WORKFLOW_TICK_SECS: i64 = 60;
const BACKLOG_TICK_SECS: i64 = 60;

fn tick_backlog_with(
    runtime: &RuntimePaths,
    project_root: &Path,
    now: Timestamp,
    mut spawn: impl FnMut(&str) -> std::io::Result<()>,
) {
    let path = runtime.lane_path("loop-backlog-tick.json");
    let previous: Option<Timestamp> = crate::disk::atomic::read_json_cache(&path);
    if previous.is_some_and(|last| now.duration_since(last).as_secs() < BACKLOG_TICK_SECS) {
        return;
    }
    // Pace failed reads and failed spawns too, including the first attempt.
    if let Err(error) = write_temp_then_rename_cache(&path, &Some(now)) {
        tracing::warn!(%error, "loop backlog tick could not publish pace cache");
        return;
    }
    let record = match StatePaths::for_project_root(project_root)
        .map_err(|error| error.to_string())
        .and_then(|paths| super::backlog::load(&paths).map_err(|error| error.to_string()))
    {
        Ok(record) => record,
        Err(error) => {
            tracing::warn!(%error, "loop backlog tick could not read waiting triggers");
            return;
        }
    };
    let records = match task_record::load() {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(%error, "loop backlog tick held: the task record is unreadable");
            return;
        }
    };
    for (key, waiting) in record.tasks {
        if waiting.triggers.is_empty() {
            continue;
        }
        let Some(name) = backlog_task_name(&records, &key) else {
            tracing::debug!(
                task = key,
                "loop backlog tick skipped a retired task's triggers"
            );
            continue;
        };
        if let Err(error) = spawn(&name) {
            tracing::warn!(task = name, %error, "loop backlog tick could not start a drain");
        }
    }
}

/// The task name a backlog key stands for: the name its live record is bound to for a task id,
/// the key itself for an older RimZ's name key, and `None` for a task no longer live.
fn backlog_task_name(records: &TaskRecords, key: &str) -> Option<String> {
    match key.parse::<crate::ids::TaskId>() {
        Ok(id) => records
            .get(&id)
            .filter(|record| record.is_live())
            .map(|record| record.binding.name.clone()),
        Err(_) => Some(key.to_owned()),
    }
}

struct ScopedTask {
    name: String,
    checkout: Option<PathBuf>,
    task: LoadedTask,
}

pub(super) fn scope_key(name: &str, checkout: &Path) -> String {
    // A tuple of strings is always JSON-serializable; unlike concatenation, it cannot collide with another pair.
    serde_json::to_string(&(name, checkout.to_string_lossy())).expect("string tuple serializes")
}

/// The key a task's runtime stamps (`loop-fire.json`, `loop-when.json`, `loop-check-ins.json`,
/// `loop-watch-recovery.json`) sit under: its task id once its record is bound, else its name,
/// joined with the firing checkout of an `each_worktree` fire.
pub(super) fn stamp_key(
    records: &TaskRecords,
    task: &LoadedTask,
    name: &str,
    checkout: Option<&Path>,
) -> String {
    let base = records
        .live(&task.key(name))
        .map_or_else(|| name.to_owned(), |(id, _)| id.to_string());
    checkout.map_or_else(|| base.clone(), |checkout| scope_key(&base, checkout))
}

/// A task's stamp under its [`stamp_key`], else under its name: what an older RimZ, or this one
/// before the task was bound, wrote.
pub(super) fn stamped<'a, T>(
    stamps: &'a BTreeMap<String, T>,
    records: &TaskRecords,
    task: &LoadedTask,
    name: &str,
    checkout: Option<&Path>,
) -> Option<&'a T> {
    stamps
        .get(&stamp_key(records, task, name, checkout))
        .or_else(|| match checkout {
            Some(checkout) => stamps.get(&scope_key(name, checkout)),
            None => stamps.get(name),
        })
}

fn scoped_tasks(
    tasks: &BTreeMap<String, LoadedTask>,
    records: &TaskRecords,
    owned: &[PathBuf],
) -> BTreeMap<String, ScopedTask> {
    let mut scoped = BTreeMap::new();
    for (name, task) in tasks {
        let entry = task.entry();
        let key = task.key(name);
        let checkouts = if entry.each_worktree {
            owned
                .iter()
                .map(|checkout| Some(crate::utils::path::normalize_path_lexical(checkout)))
                .collect()
        } else {
            vec![None]
        };
        for checkout in checkouts {
            let launched_in = checkout.clone().unwrap_or_else(|| entry.run_dir());
            if records.launched(entry, &key, &launched_in).is_some() {
                continue;
            }
            scoped.insert(
                stamp_key(records, task, name, checkout.as_deref()),
                ScopedTask {
                    name: name.clone(),
                    checkout,
                    task: task.clone(),
                },
            );
        }
    }
    scoped
}

/// Whether a launch actually put a runner on the host. A `NotStarted` launch
/// has already recorded its own `start failed` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub(super) enum LaunchOutcome {
    Started,
    NotStarted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopRunHost {
    /// Ordinary detached child, used by the elder and signal emitters.
    Detached,
    /// External non-systemd tick child that must outlive the timer's process group.
    IsolatedProcessGroup,
    /// External systemd tick child that must leave the service cgroup.
    TransientScope,
}

#[doc(hidden)]
pub fn fire_due_tasks(
    runtime: &RuntimePaths,
    project_root: Option<&Path>,
    now: &ZonedDateTime,
    host: LoopRunHost,
    ci_source: Option<&CiSource>,
) {
    let project_root = project_root
        .map(Path::to_path_buf)
        .or_else(|| workspace_project_root(runtime));
    let tasks = runnable_tasks_for(runtime, project_root.as_deref());
    fire_tasks(
        runtime,
        project_root.as_deref(),
        tasks,
        now,
        host,
        ci_source,
    );
    if let Some(root) = project_root.as_deref() {
        tick_workflows(runtime, root, now.timestamp(), host);
        tick_backlog_with(runtime, root, now.timestamp(), |name| {
            spawn_loop_drain(runtime, root, name, host)
        });
        spawn_settle(runtime, root, now.timestamp(), host);
    }
}

/// Spawn the room's settle pass when an open fire mark no process still runs waits for it, at
/// most once per tick interval: the pace stamp is published before the spawn.
fn spawn_settle(runtime: &RuntimePaths, project_root: &Path, now: Timestamp, host: LoopRunHost) {
    let path = runtime.lane_path("loop-settle.json");
    let last: Option<Timestamp> = crate::disk::atomic::read_json_cache(&path);
    if last.is_some_and(|last| now.duration_since(last).as_secs() < WORKFLOW_TICK_SECS)
        || !super::run_log::has_open_fires(project_root)
    {
        return;
    }
    if let Err(error) = write_temp_then_rename_cache(&path, &Some(now)) {
        tracing::warn!(%error, "loop tick could not publish the settle pace");
        return;
    }
    if cfg!(test) {
        return;
    }
    let args: Vec<OsString> = vec![
        "--root".into(),
        project_root.as_os_str().into(),
        "loop".into(),
        "settle".into(),
    ];
    let (program, args) = loop_run_command(host, &crate::proc::rimz_exe(), &args, "loop settle");
    let spawned = if host == LoopRunHost::Detached {
        crate::child_process::spawn_detached_rimz(runtime, &args, "loop-settle").map(|()| None)
    } else {
        crate::child_process::spawn_detached_program(&program, &args, runtime, "loop-settle")
    };
    match spawned {
        Ok(Some(pid)) if host == LoopRunHost::TransientScope => {
            wait_for_scope(pid, "loop settle");
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%error, "loop tick could not spawn the settle pass"),
    }
}

fn tick_workflows(runtime: &RuntimePaths, project_root: &Path, now: Timestamp, host: LoopRunHost) {
    let records = match StatePaths::for_project_root(project_root)
        .map_err(|error| error.to_string())
        .and_then(|state| {
            crate::store::workflow_run::list(&state).map_err(|error| error.to_string())
        }) {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(%error, "workflow tick could not read runs");
            return;
        }
    };
    let path = runtime.lane_path("workflow-tick.json");
    let previous: BTreeMap<crate::ids::WorkflowRunId, Timestamp> =
        crate::disk::atomic::read_json_cache(&path);
    let mut stamps = BTreeMap::new();
    let mut due = Vec::new();
    for record in records {
        let last = previous.get(&record.id).copied();
        if script_run_due(&record, last, now) {
            stamps.insert(record.id.clone(), now);
            due.push(record.id);
        } else if let Some(last) = last.filter(|_| record.needs_tick()) {
            stamps.insert(record.id, last);
        }
    }
    if stamps == previous {
        return;
    }
    if let Err(error) = write_temp_then_rename_cache(&path, &stamps) {
        tracing::warn!(%error, "workflow tick could not publish pace cache");
        return;
    }
    for id in due {
        if cfg!(test) {
            continue;
        }
        spawn_workflow_advance(runtime, project_root, &id, host);
    }
}

/// Whether the tick advances a script run whose last tick advance was `last`: when an unpaused
/// step expiry, a sleep wake time, an unpaused run timeout, or a give-up passed since then, and
/// once a tick while it needs one.
fn script_run_due(
    record: &crate::store::workflow_run::Record,
    last: Option<Timestamp>,
    now: Timestamp,
) -> bool {
    let paced = last.is_none_or(|last| now.duration_since(last).as_secs() >= WORKFLOW_TICK_SECS);
    if paced && record.needs_tick() {
        return true;
    }
    if record.ended.is_some() {
        return false;
    }
    let step_instants = record.open.values().flat_map(|step| {
        let expires = step.paused.is_none().then_some(step.expires).flatten();
        let work_instant = match step.work {
            crate::store::workflow_run::Work::Workflow { give_up, .. } => give_up,
            crate::store::workflow_run::Work::Sleep { until } => Some(until),
            _ => None,
        };
        [expires, work_instant]
    });
    let run_expires = record
        .bounds
        .paused
        .is_none()
        .then_some(record.bounds.expires)
        .flatten();
    step_instants
        .chain([run_expires, record.give_up])
        .flatten()
        .any(|at| at <= now && last.is_none_or(|last| last < at))
}

/// An advance outlives the tick the way a loop run does: under the systemd
/// timer it leaves the oneshot service's cgroup, which is killed on exit.
fn workflow_advance_command(
    host: LoopRunHost,
    exe: &Path,
    project_root: &Path,
    id: &crate::ids::WorkflowRunId,
) -> (OsString, Vec<OsString>) {
    let args = crate::harness::workflow_run::advance_args(project_root, id);
    loop_run_command(host, exe, &args, &format!("workflow {id}"))
}

fn spawn_workflow_advance(
    runtime: &RuntimePaths,
    project_root: &Path,
    id: &crate::ids::WorkflowRunId,
    host: LoopRunHost,
) {
    let (program, args) =
        workflow_advance_command(host, &crate::proc::rimz_exe(), project_root, id);
    let spawned = if host == LoopRunHost::Detached {
        crate::child_process::spawn_detached_rimz(runtime, &args, "workflow-tick").map(|()| None)
    } else {
        crate::child_process::spawn_detached_program(&program, &args, runtime, "workflow-tick")
    };
    match spawned {
        Ok(Some(pid)) if host == LoopRunHost::TransientScope => {
            wait_for_scope(pid, &format!("workflow {id}"));
        }
        Ok(_) => {}
        Err(error) => tracing::warn!(%id, %error, "workflow tick could not spawn advance"),
    }
}

fn fire_tasks(
    runtime: &RuntimePaths,
    project_root: Option<&Path>,
    tasks: BTreeMap<String, LoadedTask>,
    now: &ZonedDateTime,
    host: LoopRunHost,
    ci_source: Option<&CiSource>,
) -> Vec<String> {
    let path = state_path(runtime);
    let records = match task_record::load() {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(%error, "loop tasks held: the task record is unreadable");
            return Vec::new();
        }
    };
    let owned = tasks
        .values()
        .find(|task| task.entry().each_worktree)
        .map(|task| {
            crate::worktree::discover_owned_cached(
                project_root.unwrap_or(&task.entry().resolved_root()),
            )
        })
        .transpose()
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "enumerating loop worktrees");
            None
        })
        .unwrap_or_default()
        .into_iter()
        .map(|worktree| worktree.marker.worktree_path)
        .collect::<Vec<_>>();
    let scoped = scoped_tasks(&tasks, &records, &owned);
    let stamps = read_state(&path);
    let stored_when = last_when_states(runtime);
    let stored_check_ins: BTreeMap<String, Timestamp> =
        crate::disk::atomic::read_json_cache(&check_in_path(runtime));
    let stored_watch_recoveries: BTreeMap<String, Timestamp> =
        crate::disk::atomic::read_json_cache(&watch_recovery_path(runtime));
    let mut state = BTreeMap::new();
    let mut when_states = BTreeMap::new();
    let mut sent_check_ins = BTreeMap::new();
    let mut watch_recoveries = BTreeMap::new();
    let mut arming = BTreeMap::new();
    for (key, scope) in &scoped {
        let (task, name, checkout) = (&scope.task, &scope.name, scope.checkout.as_deref());
        if let Some(stamp) = stamped(&stamps, &records, task, name, checkout) {
            state.insert(key.clone(), *stamp);
        }
        if let Some(when) = stamped(&stored_when, &records, task, name, checkout) {
            when_states.insert(key.clone(), when.clone());
        }
        if let Some(armed_at) = stamped(&stored_check_ins, &records, task, name, checkout) {
            sent_check_ins.insert(key.clone(), *armed_at);
        }
        if let Some(recovered_at) =
            stamped(&stored_watch_recoveries, &records, task, name, checkout)
        {
            watch_recoveries.insert(key.clone(), *recovered_at);
        }
        if let Some((_, record)) = records.live(&task.key(name))
            && let Some(entry) = record.arming
        {
            arming.insert(task.key(key), entry);
        }
    }
    let tasks: BTreeMap<_, _> = scoped
        .iter()
        .map(|(key, scope)| (key.clone(), scope.task.clone()))
        .collect();
    let windows = when::WindowReadings::new(Some(runtime), now.timestamp());
    // A watch row's watcher is its runner, probed by row name like the run lock.
    let lost_runners: BTreeSet<String> = tasks
        .iter()
        .filter(|(name, task)| {
            if ArmState::resolve(arming.get(&task.key(name)), task.source(), now.timestamp())
                != ArmState::Live
            {
                return false;
            }
            let stamp = state.get(*name).copied();
            if watcher_lost(
                task,
                &scoped[*name].name,
                stamp,
                watch_recoveries.get(*name).copied(),
                now.timestamp(),
            ) {
                return true;
            }
            stamp.is_some_and(|stamp| {
                (fire_at_retry_due(fire_at(task), stamp, now.timestamp())
                    || (once_condition_retry_due(task, stamp, now.timestamp())
                        && latched(task, when_states.get(*name))))
                    && runner_lost(runtime, &records, &scoped[*name].name, task, stamp)
            })
        })
        .map(|(name, _)| name.clone())
        .collect();
    let verdicts = tasks
        .iter()
        .filter_map(|(name, task)| {
            if !state.contains_key(name)
                || ArmState::resolve(arming.get(&task.key(name)), task.source(), now.timestamp())
                    != ArmState::Live
            {
                return None;
            }
            match &task.trigger().as_ref().ok()?.trigger {
                Trigger::Condition { expr, .. } => {
                    let scope = scoped[name]
                        .checkout
                        .clone()
                        .unwrap_or_else(|| task.entry().run_dir());
                    // A task fired on a true reading cannot fire again without a retry, so
                    // fenced and true plan alike there and the fence's git reads are skipped.
                    // A lost one-shot runner's retry is a fire, so it reads the fence.
                    let refire_blocked = !task.entry().dedupes_checkout()
                        && latched(task, when_states.get(name))
                        && !lost_runners.contains(name);
                    let verdict = when::evaluate(
                        expr,
                        &scope,
                        ci_source,
                        task.entry().provider.as_ref(),
                        task.entry().account.as_ref(),
                        &windows,
                    )
                    .freshen(
                        expr,
                        &scope,
                        ci_source,
                        state.get(name).copied(),
                        None,
                        !refire_blocked,
                    );
                    Some((name.clone(), verdict))
                }
                Trigger::Schedule(_) | Trigger::Signal { .. } | Trigger::Watch(_) => None,
            }
        })
        .collect();
    let (mut actions, mut next_state, next_when) = plan(
        &tasks,
        &state,
        &arming,
        now,
        &when_states,
        &verdicts,
        &lost_runners,
    );
    let mut next_watch_recoveries = watch_recoveries;
    let mut paced_recoveries = BTreeSet::new();
    for (name, action) in &actions {
        if matches!(action, Action::WatchLost)
            && recorded_watch_verdict(&tasks[name], &scoped[name].name).is_some()
        {
            next_watch_recoveries.insert(name.clone(), now.timestamp());
            paced_recoveries.insert(name.clone());
        }
    }
    if next_watch_recoveries != stored_watch_recoveries
        && let Err(err) =
            write_temp_then_rename_cache(&watch_recovery_path(runtime), &next_watch_recoveries)
    {
        tracing::warn!(workspace = %runtime.workspace_id, error = %err, "sidebar: failed to record loop watch recovery pace");
        actions.retain(|(name, action)| {
            !(matches!(action, Action::WatchLost) && paced_recoveries.contains(name))
        });
        for name in &paced_recoveries {
            match state.get(name).copied() {
                Some(previous) => {
                    next_state.insert(name.clone(), previous);
                }
                None => {
                    next_state.remove(name);
                }
            }
        }
    }
    // Against the stored maps, so a dropped or respelled stamp is written too.
    if next_state != stamps
        && let Err(err) = write_temp_then_rename_cache(&path, &next_state)
    {
        tracing::warn!(
            workspace = %runtime.workspace_id,
            tags.operation = "loop_fire.write_state",
            error = &err as &dyn std::error::Error,
            "sidebar: failed to record loop task fire state",
        );
        return Vec::new();
    }
    if next_when != stored_when
        && let Err(err) = write_temp_then_rename_cache(&when_state_path(runtime), &next_when)
    {
        tracing::warn!(workspace = %runtime.workspace_id, error = %err, "sidebar: failed to record loop condition state");
        actions.retain(|(name, action)| {
            !matches!(action, Action::Fire | Action::Expire)
                || !tasks[name]
                    .trigger()
                    .as_ref()
                    .is_ok_and(|parsed| matches!(parsed.trigger, Trigger::Condition { .. }))
        });
    }
    let (due_check_ins, mut sent) = check_ins(
        &tasks,
        &verdicts,
        &arming,
        &next_when,
        &sent_check_ins,
        now.timestamp(),
    );
    let readings = |key: &str| {
        verdicts
            .get(key)
            .map(|verdict| verdict.readings.clone())
            .unwrap_or_default()
    };
    let mut fired = Vec::new();
    for (key, armed_at) in due_check_ins {
        let name = &scoped[&key].name;
        let Some(signal) = when_signal(
            &tasks[&key],
            name,
            now.timestamp(),
            readings(&key),
            |elapsed_ms| WatchVerdict::NotMet { elapsed_ms },
        ) else {
            continue;
        };
        if spawn_loop_run(
            runtime,
            &tasks[&key],
            project_root,
            name,
            Some((&signal, Timestamp::now())),
            None,
            scoped[&key].checkout.as_deref(),
            host,
        ) == LaunchOutcome::Started
        {
            fired.push(name.clone());
            sent.insert(key, armed_at);
        }
    }
    if sent != stored_check_ins
        && let Err(err) = write_temp_then_rename_cache(&check_in_path(runtime), &sent)
    {
        tracing::warn!(workspace = %runtime.workspace_id, error = %err, "sidebar: failed to record loop check-ins; a sent one may go again");
    }
    for (name, action) in actions {
        match action {
            Action::Arm => {}
            Action::Expire => {
                let readings = readings(&name);
                let (task, name) = (&tasks[&name], &scoped[&name].name);
                let Some(signal) =
                    when_signal(task, name, now.timestamp(), readings, |elapsed_ms| {
                        WatchVerdict::TimedOut { elapsed_ms }
                    })
                else {
                    continue;
                };
                if spawn_loop_run(
                    runtime,
                    task,
                    project_root,
                    name,
                    Some((&signal, Timestamp::now())),
                    None,
                    None,
                    host,
                ) == LaunchOutcome::Started
                {
                    fired.push(name.clone());
                }
            }
            Action::Fire => {
                // plan omits invalid triggers before producing any action.
                let condition = match &tasks[&name]
                    .trigger()
                    .as_ref()
                    .expect("the planner fires only valid triggers")
                    .trigger
                {
                    Trigger::Condition { expr, .. } => Some(ConditionEvidence {
                        since: Some(next_when[&name].since),
                        when: expr.to_string(),
                        hold: tasks[&name].entry().hold.clone(),
                        held_ms: u64::try_from(
                            now.timestamp()
                                .duration_since(next_when[&name].since)
                                .as_millis(),
                        )
                        .unwrap_or(0),
                        readings: verdicts[&name].readings.clone(),
                    }),
                    Trigger::Schedule(_) | Trigger::Signal { .. } | Trigger::Watch(_) => None,
                };
                if spawn_loop_run(
                    runtime,
                    &tasks[&name],
                    project_root,
                    &scoped[&name].name,
                    None,
                    condition.as_ref(),
                    scoped[&name].checkout.as_deref(),
                    host,
                ) == LaunchOutcome::Started
                {
                    fired.push(scoped[&name].name.clone());
                }
            }
            Action::WatchLost => {
                let key = name;
                let name = scoped[&key].name.clone();
                let signal_name = match format!("shell.{name}").parse() {
                    Ok(signal_name) => signal_name,
                    Err(err) => {
                        tracing::debug!(
                            task = %name,
                            error = %err,
                            "loop watcher with invalid derived signal skipped by elder fire"
                        );
                        continue;
                    }
                };
                let arm_stamp = state.get(&key).copied().unwrap_or_else(|| now.timestamp());
                let watch = match lost_watch_outcome(
                    &tasks[&key],
                    &name,
                    arm_stamp,
                    now.timestamp(),
                ) {
                    Ok(outcome) => outcome,
                    Err(err) => {
                        tracing::warn!(task = %name, error = %err, "resolving lost watcher output");
                        continue;
                    }
                };
                let signal = Signal {
                    name: signal_name,
                    payload: serde_json::Map::new(),
                    source: crate::store::event::SignalSource::Watch,
                    watch: Some(watch),
                };
                if spawn_loop_run(
                    runtime,
                    &tasks[&key],
                    project_root,
                    &name,
                    Some((&signal, Timestamp::now())),
                    None,
                    None,
                    host,
                ) == LaunchOutcome::Started
                {
                    fired.push(name);
                }
            }
        }
    }
    fired
}

/// The signal a `when` self wait's check-in or expiry fires with: `watch.<name>`, carrying
/// `verdict` for the time since it armed and the tick's condition `readings`. A not-met one keeps
/// the row; a timed-out one retires it.
fn when_signal(
    task: &LoadedTask,
    name: &str,
    now: Timestamp,
    readings: BTreeMap<String, Option<String>>,
    verdict: fn(u64) -> WatchVerdict,
) -> Option<Signal> {
    let armed_at = task.entry().wait_meta.as_ref()?.armed_at;
    let signal_name = match format!("watch.{name}").parse() {
        Ok(signal_name) => signal_name,
        Err(err) => {
            tracing::debug!(task = %name, error = %err, "check-in with an invalid signal name skipped");
            return None;
        }
    };
    Some(Signal {
        name: signal_name,
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Watch,
        watch: Some(crate::harness::signal::WatchOutcome {
            verdict: verdict(u64::try_from(now.duration_since(armed_at).as_millis()).unwrap_or(0)),
            output: String::new(),
            output_path: None,
            summary: crate::disk::summary::FileSummary::default(),
            readings,
        }),
    })
}

fn lost_watch_outcome(
    task: &LoadedTask,
    name: &str,
    arm_stamp: Timestamp,
    now: Timestamp,
) -> anyhow::Result<crate::harness::signal::WatchOutcome> {
    let paths = StatePaths::for_project_root(&task.entry().resolved_root())?;
    let path = super::signal::wait_output_path(&paths, name, task.entry());
    let verdict =
        super::signal::read_wait_verdict(&paths, name, task.entry()).unwrap_or_else(|| {
            let armed_at = task
                .entry()
                .wait_meta
                .as_ref()
                .map_or(arm_stamp, |meta| meta.armed_at);
            let elapsed_ms = u64::try_from(now.duration_since(armed_at).as_millis()).unwrap_or(0);
            WatchVerdict::Lost {
                detail: "watcher process exited without reporting".to_owned(),
                elapsed_ms,
            }
        });
    let output = match super::signal::read_wait_tail(&path) {
        Ok(output) => output,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(task = name, error = %err, "reading lost watcher output");
            }
            String::new()
        }
    };
    Ok(crate::harness::signal::WatchOutcome::measured(
        verdict, output, &path,
    ))
}

pub(super) fn workspace_project_root(runtime: &RuntimePaths) -> Option<PathBuf> {
    let paths = StatePaths::for_workspace(runtime.workspace_id.clone()).ok()?;
    match record::read(&paths.workspace_record) {
        Ok(record) => Some(record.project_root),
        Err(err) => {
            tracing::debug!(
                workspace = %runtime.workspace_id,
                error = &err as &dyn std::error::Error,
                "loop elder skipped project tasks without workspace record"
            );
            None
        }
    }
}

pub(super) fn deadline_expired_at(entry: &crate::config::TaskEntry, now: Timestamp) -> bool {
    entry.deadline.is_some_and(|deadline| now >= deadline)
}

type PlannedTasks = (
    Vec<(String, Action)>,
    BTreeMap<String, Timestamp>,
    BTreeMap<String, WhenState>,
);

fn plan(
    tasks: &BTreeMap<String, LoadedTask>,
    state: &BTreeMap<String, Timestamp>,
    arming_entries: &BTreeMap<String, Arming>,
    now: &ZonedDateTime,
    when_states: &BTreeMap<String, WhenState>,
    verdicts: &BTreeMap<String, Verdict>,
    lost_runners: &BTreeSet<String>,
) -> PlannedTasks {
    let mut actions = Vec::new();
    let mut next_state = BTreeMap::new();
    let mut next_when = BTreeMap::new();
    for (name, task) in tasks {
        let parsed = match task.trigger() {
            Ok(parsed) => parsed,
            Err(err) => {
                tracing::debug!(
                    task = %name,
                    error = %err,
                    "invalid loop task skipped by elder fire"
                );
                continue;
            }
        };
        let key = task.key(name);
        let arming = arming_entries.get(&key);
        let arm_state = ArmState::resolve(arming, task.source(), now.timestamp());
        let instant = match &parsed.trigger {
            Trigger::Schedule(schedule) => schedule.schedule.instant(),
            _ => None,
        };
        match state.get(name).copied() {
            // An absolute one-shot has no later occurrence, so arming it past
            // due would strand it: it fires on its first live sight instead.
            None if instant.is_some_and(|at| at <= now.timestamp()) => {
                if arm_state == ArmState::Live {
                    actions.push((name.clone(), Action::Fire));
                    next_state.insert(name.clone(), now.timestamp());
                }
            }
            // A short watched command can finish and lose its watcher's delivery before any elder
            // tick stamps the row; recover its recorded verdict on first live sight.
            None if matches!(&parsed.trigger, Trigger::Watch(_))
                && arm_state == ArmState::Live
                && lost_runners.contains(name) =>
            {
                actions.push((name.clone(), Action::WatchLost));
                next_state.insert(name.clone(), now.timestamp());
            }
            None => {
                actions.push((name.clone(), Action::Arm));
                next_state.insert(name.clone(), now.timestamp());
            }
            Some(last_fire) if arm_state != ArmState::Live => {
                next_state.insert(name.clone(), last_fire);
                if matches!(parsed.trigger, Trigger::Condition { .. })
                    && let Some(state) = when_states.get(name)
                {
                    next_when.insert(name.clone(), state.clone());
                }
            }
            Some(last_fire) if matches!(parsed.trigger, Trigger::Condition { .. }) => {
                next_state.insert(name.clone(), last_fire);
                let Trigger::Condition { expr, hold } = &parsed.trigger else {
                    // The match guard admits only condition triggers.
                    unreachable!("condition arm")
                };
                // Past its `expires` unmet, a self watch wakes once naming its timeout; the latch
                // keeps that to once, and a lost runner's retry sends it again.
                let expired = task
                    .entry()
                    .expires
                    .is_some_and(|expires| now.timestamp() >= expires);
                if expired
                    && verdicts
                        .get(name)
                        .is_some_and(|verdict| verdict.truth != Some(true))
                    && (!latched(task, when_states.get(name)) || lost_runners.contains(name))
                {
                    actions.push((name.clone(), Action::Expire));
                    next_state.insert(name.clone(), now.timestamp());
                    next_when.insert(
                        name.clone(),
                        WhenState {
                            fingerprint: Some((expr.to_string(), *hold, task.entry().run_dir())),
                            since: now.timestamp(),
                            fired: true,
                        },
                    );
                    continue;
                }
                match verdicts.get(name).map(|verdict| verdict.truth) {
                    Some(Some(true)) => {}
                    // Unknown holds: no fire, and the clock and latch are neither started nor
                    // dropped, whatever key is unread. An expired watch's latch holds on unmet
                    // too, so its timeout wakes once.
                    truth @ (Some(None) | Some(Some(false)) | None) => {
                        if (truth == Some(None) || expired)
                            && let Some(state) = when_states.get(name)
                        {
                            next_when.insert(name.clone(), state.clone());
                        }
                        continue;
                    }
                }
                let fingerprint = Some((expr.to_string(), *hold, task.entry().run_dir()));
                let mut state = when_states
                    .get(name)
                    .filter(|state| state.matches_condition(expr, *hold, &task.entry().run_dir()))
                    .cloned()
                    .unwrap_or(WhenState {
                        fingerprint,
                        since: now.timestamp(),
                        fired: false,
                    });
                let elapsed =
                    u128::try_from(now.timestamp().duration_since(state.since).as_millis())
                        .unwrap_or(0);
                let retry_due = if task.entry().dedupes_checkout() {
                    now.timestamp().duration_since(last_fire).as_secs() >= RESIDENT_RETRY_SECS
                } else {
                    once_condition_retry_due(task, last_fire, now.timestamp())
                        && lost_runners.contains(name)
                };
                if (!state.fired || retry_due)
                    && elapsed >= hold.map_or(0, |duration| duration.as_millis())
                {
                    actions.push((name.clone(), Action::Fire));
                    next_state.insert(name.clone(), now.timestamp());
                    state.fired = true;
                }
                next_when.insert(name.clone(), state);
            }
            Some(last_fire)
                if matches!(&parsed.trigger, Trigger::Schedule(schedule) if schedule.schedule.due(
                    if instant.is_some() {
                        last_fire
                    } else {
                        arming::effective_last_fire(last_fire, arming, now.timestamp())
                    },
                    now,
                )) =>
            {
                actions.push((name.clone(), Action::Fire));
                next_state.insert(name.clone(), now.timestamp());
            }
            // A stamped instant is never due again, so a runner lost before it
            // recorded the attempt would leave the row listed and dead.
            Some(last_fire)
                if fire_at_retry_due(instant, last_fire, now.timestamp())
                    && lost_runners.contains(name) =>
            {
                actions.push((name.clone(), Action::Fire));
                next_state.insert(name.clone(), now.timestamp());
            }
            Some(_)
                if matches!(&parsed.trigger, Trigger::Watch(_)) && lost_runners.contains(name) =>
            {
                actions.push((name.clone(), Action::WatchLost));
                next_state.insert(name.clone(), now.timestamp());
            }
            Some(last_fire) => {
                next_state.insert(name.clone(), last_fire);
            }
        }
    }
    (actions, next_state, next_when)
}

/// The `when` self waits whose one check-in is due, each with its arming instant: read unmet
/// on this tick (`verdicts`), live, not fired, and armed at least their `timeout` ago. Also
/// answers each row's arming instant whose check-in went, `sent` carried over for the rows
/// still armed so, which keeps a check-in to once; the caller adds a due one once its fire
/// starts.
fn check_ins(
    tasks: &BTreeMap<String, LoadedTask>,
    verdicts: &BTreeMap<String, Verdict>,
    arming_entries: &BTreeMap<String, Arming>,
    when_states: &BTreeMap<String, WhenState>,
    sent: &BTreeMap<String, Timestamp>,
    now: Timestamp,
) -> (Vec<(String, Timestamp)>, BTreeMap<String, Timestamp>) {
    let mut due = Vec::new();
    let mut kept = BTreeMap::new();
    for (name, task) in tasks {
        let entry = task.entry();
        let Some(armed_at) = entry.wait_meta.as_ref().map(|meta| meta.armed_at) else {
            continue;
        };
        if sent.get(name) == Some(&armed_at) {
            kept.insert(name.clone(), armed_at);
            continue;
        }
        let Some(check_in) = entry
            .timeout
            .as_deref()
            .and_then(|timeout| crate::utils::time::parse_compact_duration(timeout).ok())
        else {
            continue;
        };
        let unmet = verdicts
            .get(name)
            .is_some_and(|verdict| verdict.truth != Some(true));
        let live = ArmState::resolve(arming_entries.get(&task.key(name)), task.source(), now)
            == ArmState::Live;
        let elapsed = now
            .duration_since(armed_at)
            .max(jiff::SignedDuration::ZERO)
            .unsigned_abs();
        if unmet && live && !latched(task, when_states.get(name)) && elapsed >= check_in {
            due.push((name.clone(), armed_at));
        }
    }
    (due, kept)
}

fn fire_at(task: &LoadedTask) -> Option<Timestamp> {
    match &task.trigger().as_ref().ok()?.trigger {
        Trigger::Schedule(schedule) => schedule.schedule.instant(),
        Trigger::Condition { .. } | Trigger::Signal { .. } | Trigger::Watch(_) => None,
    }
}

/// Whether a `fire-at` row was dispatched at or after its instant, at least
/// the retry grace ago.
fn fire_at_retry_due(instant: Option<Timestamp>, last_fire: Timestamp, now: Timestamp) -> bool {
    instant.is_some_and(|at| last_fire >= at)
        && now.duration_since(last_fire).as_secs() >= FIRE_AT_RETRY_SECS
}

/// Whether a one-shot condition row was dispatched at least the retry grace ago.
/// A deduping row keeps its own resident retry, and a fan-out row locks and
/// keys its state per checkout, which `runner_lost` does not read.
fn once_condition_retry_due(task: &LoadedTask, last_fire: Timestamp, now: Timestamp) -> bool {
    task.trigger()
        .as_ref()
        .is_ok_and(|parsed| parsed.once && matches!(parsed.trigger, Trigger::Condition { .. }))
        && !task.entry().dedupes_checkout()
        && !task.entry().each_worktree
        && now.duration_since(last_fire).as_secs() >= FIRE_AT_RETRY_SECS
}

/// Whether a condition row's latch is fired for its current condition.
fn latched(task: &LoadedTask, state: Option<&WhenState>) -> bool {
    let Ok(parsed) = task.trigger() else {
        return false;
    };
    let Trigger::Condition { expr, hold } = &parsed.trigger else {
        return false;
    };
    state.is_some_and(|state| {
        state.fired && state.matches_condition(expr, *hold, &task.entry().run_dir())
    })
}

/// Whether the runner dispatched at `stamp` is gone without a record: nothing
/// holds the task's run lock and no attempt was recorded since. Neither a
/// `fire-at` row nor a retried one-shot condition fans out, so its runner locks
/// under the bare name.
fn runner_lost(
    runtime: &RuntimePaths,
    records: &TaskRecords,
    name: &str,
    task: &LoadedTask,
    stamp: Timestamp,
) -> bool {
    let root = task.entry().resolved_root();
    let ids = records.ids_named(name);
    super::run_lock::held(runtime, name, &ids).is_ok_and(|held| !held)
        && !attempt_recorded_since((root.clone(), name.to_owned(), stamp), || {
            run_log::has_recorded_attempt_since(&logs_dir(), &task.key(name), &root, stamp)
        })
}

/// The stamps whose runner recorded an attempt, by resolved root and task name.
type RecordedAttempt = (PathBuf, String, Timestamp);

/// A recorded attempt never un-records, so a row still listed after one (its
/// removal failed) reads the machine-wide history once per stamp, not on every
/// pass, and a rotation that drops the row cannot make it fire again.
static RECORDED_ATTEMPTS: Mutex<BTreeSet<RecordedAttempt>> = Mutex::new(BTreeSet::new());

/// Remembers a positive `scan` for `key` for the life of the process; a
/// negative one is read again on the next call.
fn attempt_recorded_since(key: RecordedAttempt, scan: impl FnOnce() -> bool) -> bool {
    if RECORDED_ATTEMPTS
        .lock()
        .is_ok_and(|recorded| recorded.contains(&key))
    {
        return true;
    }
    let recorded = scan();
    if recorded && let Ok(mut memo) = RECORDED_ATTEMPTS.lock() {
        memo.insert(key);
    }
    recorded
}

/// Whether a watch row should be recovered by the elder: not paced by a recent recovery dispatch,
/// no watcher holding its lock, and either past the lost grace since `last_fire` or carrying a
/// valid arming-matched terminal verdict sidecar. Within grace, `verdict.json` is re-read after
/// observing the lock free so a watcher whose `loop run` just consumed the row and cleared
/// `verdict.json` does not draw a second run. The watcher locks under the row `name`, which a
/// bound row's stamp key is not.
fn watcher_lost(
    task: &LoadedTask,
    name: &str,
    last_fire: Option<Timestamp>,
    recovered_at: Option<Timestamp>,
    now: Timestamp,
) -> bool {
    if !task
        .trigger()
        .as_ref()
        .is_ok_and(|parsed| matches!(parsed.trigger, Trigger::Watch(_)))
        || watch_recovery_paced(task, recovered_at, now)
    {
        return false;
    }
    let past_grace =
        last_fire.is_some_and(|stamp| now.duration_since(stamp).as_secs() > WATCH_LOST_GRACE_SECS);
    if past_grace {
        watcher_missing(task, name)
    } else {
        recorded_watch_verdict(task, name).is_some()
            && watcher_missing(task, name)
            && recorded_watch_verdict(task, name).is_some()
    }
}

fn watch_recovery_paced(
    task: &LoadedTask,
    recovered_at: Option<Timestamp>,
    now: Timestamp,
) -> bool {
    recovered_at.is_some_and(|at| {
        now.duration_since(at).as_secs() <= WATCH_LOST_GRACE_SECS
            && task
                .entry()
                .wait_meta
                .as_ref()
                .is_none_or(|meta| meta.armed_at <= at)
    })
}

fn recorded_watch_verdict(task: &LoadedTask, name: &str) -> Option<WatchVerdict> {
    let paths = StatePaths::for_project_root(&task.entry().resolved_root()).ok()?;
    super::signal::read_wait_verdict(&paths, name, task.entry())
}

fn watcher_missing(task: &LoadedTask, name: &str) -> bool {
    let Ok(state) = StatePaths::for_project_root(&task.entry().resolved_root()) else {
        return false;
    };
    let Ok(runtime) = RuntimePaths::for_state(&state) else {
        return false;
    };
    super::signal::watcher_info(&runtime, name).is_ok_and(|info| info.is_none())
}

pub(super) fn runnable_tasks_for(
    runtime: &RuntimePaths,
    project_root: Option<&Path>,
) -> BTreeMap<String, LoadedTask> {
    let mut tasks = workspace_runnable_tasks(runtime, project_root);
    tasks.retain(|_, task| !is_untrusted(task));
    tasks
}

/// The workspace's runnable tasks, untrusted project tasks included.
pub(super) fn workspace_runnable_tasks(
    runtime: &RuntimePaths,
    project_root: Option<&Path>,
) -> BTreeMap<String, LoadedTask> {
    workspace_tasks(
        TaskCatalog::load_lenient(project_root).runnable().clone(),
        &runtime.workspace_id,
    )
}

pub(super) fn is_untrusted(task: &LoadedTask) -> bool {
    matches!(
        task.source(),
        super::catalog::TaskSource::Project { state }
            if state != crate::trust::TrustState::Trusted
    )
}

fn workspace_tasks(
    tasks: BTreeMap<String, LoadedTask>,
    workspace_id: &WorkspaceId,
) -> BTreeMap<String, LoadedTask> {
    tasks
        .into_iter()
        .filter(|(_, task)| {
            WorkspaceId::from_project_root(&task.entry().resolved_root()) == *workspace_id
        })
        .collect()
}

fn read_state(path: &Path) -> BTreeMap<String, Timestamp> {
    let Ok(bytes) = std::fs::read(path) else {
        return BTreeMap::new();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

pub fn last_stamps(runtime: &RuntimePaths) -> BTreeMap<String, Timestamp> {
    read_state(&state_path(runtime))
}

pub fn last_when_states(runtime: &RuntimePaths) -> BTreeMap<String, WhenState> {
    crate::disk::atomic::read_json_cache(&when_state_path(runtime))
}

fn state_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("loop-fire.json")
}

fn when_state_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("loop-when.json")
}

/// The arming instant of each `when` self wait whose check-in went, by row key.
fn check_in_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("loop-check-ins.json")
}

/// When the elder last dispatched recorded-verdict watch recovery for a row, by stamp key, so
/// consecutive ticks do not double-spawn while a detached recovery runner is in flight.
fn watch_recovery_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("loop-watch-recovery.json")
}

#[expect(
    clippy::too_many_arguments,
    reason = "explicit task, trigger and checkout at the helper boundary"
)]
pub(super) fn spawn_loop_run(
    runtime: &RuntimePaths,
    task: &LoadedTask,
    project_root: Option<&Path>,
    name: &str,
    signal: Option<(&Signal, Timestamp)>,
    condition: Option<&ConditionEvidence>,
    checkout: Option<&Path>,
    host: LoopRunHost,
) -> LaunchOutcome {
    let encoded = encode_signal(signal);
    let signal = signal.map(|(signal, _)| signal);
    let encoded = match encoded {
        Ok(encoded) => encoded,
        Err(reason) => return record_start_failed(task, name, signal, condition, checkout, reason),
    };
    let encoded_condition = match condition.map(serde_json::to_string).transpose() {
        Ok(encoded) => encoded,
        Err(err) => {
            return record_start_failed(task, name, signal, condition, checkout, err.to_string());
        }
    };
    let args = loop_run_args(
        project_root,
        name,
        encoded.as_deref(),
        encoded_condition.as_deref(),
        checkout,
    );
    let (program, args) = loop_run_command(host, &crate::proc::rimz_exe(), &args, name);
    tracing::info!(
        target: crate::observability::BREADCRUMB_TARGET,
        task = name,
        "loop scheduler firing task",
    );
    let before = Timestamp::now();
    let spawned = if host == LoopRunHost::Detached {
        crate::child_process::spawn_detached_rimz(runtime, &args, "loop-run").map(|()| None)
    } else {
        crate::child_process::spawn_detached_program(&program, &args, runtime, "loop-run")
    };
    match spawned {
        Ok(Some(pid)) if host == LoopRunHost::TransientScope => {
            if wait_for_scope(pid, name) == ScopeHandoff::ChildGone
                && !run_log::has_scheduled_row_since(
                    &logs_dir(),
                    &task.key(name),
                    &task.entry().resolved_root(),
                    checkout,
                    before,
                )
                && !recorded_launch(task, name, checkout)
            {
                return record_start_failed(
                    task,
                    name,
                    signal,
                    condition,
                    checkout,
                    "runner exited before the scope hand-off and left no history row".to_owned(),
                );
            }
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!(
                task = name,
                tags.operation = "loop_fire.spawn",
                error = &err as &dyn std::error::Error,
                "sidebar: failed to spawn loop task",
            );
            return record_start_failed(task, name, signal, condition, checkout, err.to_string());
        }
    }
    LaunchOutcome::Started
}

fn recorded_launch(task: &LoadedTask, name: &str, checkout: Option<&Path>) -> bool {
    let entry = task.entry();
    let checkout = checkout
        .map(Path::to_path_buf)
        .unwrap_or_else(|| entry.run_dir());
    entry.dedupes_checkout()
        && task_record::load().is_ok_and(|records| {
            records
                .launched(entry, &task.key(name), &checkout)
                .is_some()
        })
}

pub(super) fn spawn_loop_drain(
    runtime: &RuntimePaths,
    project_root: &Path,
    name: &str,
    host: LoopRunHost,
) -> std::io::Result<()> {
    let mut args = loop_run_args(Some(project_root), name, None, None, None);
    args.push("--drain".into());
    if host == LoopRunHost::Detached {
        return crate::child_process::spawn_detached_rimz(runtime, &args, "loop-drain");
    }
    let (program, args) = loop_run_command(host, &crate::proc::rimz_exe(), &args, name);
    if let Some(pid) =
        crate::child_process::spawn_detached_program(&program, &args, runtime, "loop-drain")?
        && host == LoopRunHost::TransientScope
    {
        wait_for_scope(pid, name);
    }
    Ok(())
}

fn record_start_failed(
    task: &LoadedTask,
    name: &str,
    signal: Option<&Signal>,
    condition: Option<&ConditionEvidence>,
    checkout: Option<&Path>,
    reason: String,
) -> LaunchOutcome {
    let mut record =
        LoopRunRecord::new(name, LoopRunResult::StartFailed, LoopRunMode::Scheduled, 0);
    record.duration_ms = None;
    record.error = Some(reason);
    record.signal = signal.map(|signal| run_log::SignalRecord {
        name: signal.name.clone(),
        payload: signal.payload.clone(),
    });
    record.condition = condition.cloned();
    if task.entry().each_worktree {
        record.checkout = Some(
            checkout
                .map(Path::to_path_buf)
                .unwrap_or_else(|| task.entry().run_dir()),
        );
    }
    run_log::record_transition(task, &record);
    LaunchOutcome::NotStarted
}

/// Encode the signal the runner is handed. Each launch encodes its own, so a
/// launch holds the `Signal` itself and a failed start can record it.
fn encode_signal(signal: Option<(&Signal, Timestamp)>) -> Result<Option<String>, String> {
    #[derive(serde::Serialize)]
    struct FiredSignal<'a> {
        #[serde(flatten)]
        signal: &'a Signal,
        arrived_at: Timestamp,
    }

    signal
        .map(|(signal, arrived_at)| {
            serde_json::to_string(&FiredSignal { signal, arrived_at })
                .map_err(|err| err.to_string())
        })
        .transpose()
}

fn loop_run_command(
    host: LoopRunHost,
    exe: &Path,
    args: &[OsString],
    name: &str,
) -> (OsString, Vec<OsString>) {
    if host != LoopRunHost::TransientScope {
        return (exe.as_os_str().to_owned(), args.to_vec());
    }
    let mut scoped = Vec::from([
        "--user".into(),
        "--scope".into(),
        "--quiet".into(),
        "--collect".into(),
        "--description".into(),
        format!("RimZ loop run {name}").into(),
        "--".into(),
        exe.as_os_str().to_owned(),
    ]);
    scoped.extend_from_slice(args);
    ("systemd-run".into(), scoped)
}

fn cgroup_changed(parent: Option<&[u8]>, child: Option<&[u8]>) -> bool {
    matches!((parent, child), (Some(parent), Some(child)) if !parent.is_empty() && !child.is_empty() && parent != child)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeHandoff {
    HandedOff,
    ChildGone,
    Pending,
}

fn scope_handoff(parent: Option<&[u8]>, child: Option<&[u8]>, live: bool) -> ScopeHandoff {
    if !live {
        return ScopeHandoff::ChildGone;
    }
    if cgroup_changed(parent, child) {
        return ScopeHandoff::HandedOff;
    }
    ScopeHandoff::Pending
}

fn wait_for_scope(pid: u32, name: &str) -> ScopeHandoff {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_secs(5);
    let parent = std::fs::read("/proc/self/cgroup").ok();
    let child_path = format!("/proc/{pid}/cgroup");
    loop {
        let child = std::fs::read(&child_path).ok();
        match scope_handoff(
            parent.as_deref(),
            child.as_deref(),
            crate::proc::process_is_live(pid, None),
        ) {
            ScopeHandoff::HandedOff => return ScopeHandoff::HandedOff,
            ScopeHandoff::ChildGone => {
                tracing::warn!(
                    task = name,
                    pid,
                    "loop run exited before the timer scope hand-off was confirmed"
                );
                return ScopeHandoff::ChildGone;
            }
            ScopeHandoff::Pending => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            tracing::warn!(
                task = name,
                pid,
                "loop run did not leave the timer cgroup within 5 seconds"
            );
            return ScopeHandoff::Pending;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(25)));
    }
}

pub(super) fn wait_loop_run(
    runtime: &RuntimePaths,
    task: &LoadedTask,
    project_root: Option<&Path>,
    name: &str,
    signal: &Signal,
    arrived_at: Timestamp,
) -> LaunchOutcome {
    let encoded = match encode_signal(Some((signal, arrived_at))) {
        Ok(encoded) => encoded,
        Err(reason) => return record_start_failed(task, name, Some(signal), None, None, reason),
    };
    let mut command = crate::child_process::detached_rimz_command(crate::proc::rimz_exe(), runtime);
    command.args(loop_run_args(
        project_root,
        name,
        encoded.as_deref(),
        None,
        None,
    ));
    // A loop run is not the arming agent's work, as on the detached path.
    crate::child_process::restore_user_temp_env(&mut command);
    match command.status() {
        Ok(status) if status.success() => {}
        Ok(status) => tracing::warn!(task = name, %status, "watched wait delivery failed"),
        Err(err) => {
            tracing::warn!(task = name, error = %err, "running watched wait delivery");
            return record_start_failed(task, name, Some(signal), None, None, err.to_string());
        }
    }
    LaunchOutcome::Started
}

fn loop_run_args(
    project_root: Option<&Path>,
    name: &str,
    signal_json: Option<&str>,
    condition_json: Option<&str>,
    checkout: Option<&Path>,
) -> Vec<OsString> {
    let mut args = Vec::<OsString>::new();
    if let Some(project_root) = project_root {
        args.extend([
            OsString::from("--root"),
            project_root.as_os_str().to_owned(),
        ]);
    }
    args.extend([OsString::from("loop"), OsString::from("run"), name.into()]);
    if let Some(checkout) = checkout {
        args.extend([OsString::from("--cwd"), checkout.as_os_str().to_owned()]);
    }
    if let Some(signal_json) = signal_json {
        args.extend([OsString::from("--signal-json"), signal_json.into()]);
    }
    if let Some(condition_json) = condition_json {
        args.extend([OsString::from("--condition-json"), condition_json.into()]);
    }
    args
}

#[cfg(test)]
mod tests;
