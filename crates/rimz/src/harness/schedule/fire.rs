//! Elder-owned loop task firing.
//!
//! The room host keeps time while a room is open; the opt-in OS
//! timer runs the same scheduler for roots without one. Runtime lanes arm tasks
//! on first sight and track hold clocks, while condition tasks claim and clear a
//! durable fired latch in `~/.rimz/loops/tasks.json` under `task_record_store::mutate`
//! before spawning the detached `rimz loop run <name>` helper, so a hot tick or
//! reboot does not spawn the same occurrence twice.
//!
//! Although this file is in the sidebar import graph, `fire_tasks` (condition fired
//! latches) and `record_start_failed` (spawn failures) are deliberate exceptions to
//! the read-only evaluation rule: they write `~/.rimz/loops/tasks.json` through
//! `task_record_store::mutate` under the `loops/tasks.lock` leaf lock rather than the
//! workspace store.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;

use jiff::{Timestamp, ZonedDateTime};

use super::{
    Trigger,
    arming::{self, ArmState, Arming},
    catalog::{LoadedTask, TaskCatalog},
    run_log::{self, LoopRunMode, LoopRunRecord, LoopRunResult},
    task_record::{self, ConditionLatch, FireMark, TaskRecords},
    task_record_store,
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

/// Durable condition-latch transition planned for one scoped task.
#[derive(Clone, Debug, PartialEq, Eq)]
enum LatchChange {
    /// Fresh fire or expiry: claim under `tasks.lock`; drop the action when the record already
    /// holds the same fingerprint.
    Claim(ConditionLatch),
    /// Persist an already-fired state (cache-only upgrade or lost-runner / resident retry)
    /// without blocking the action when the record already holds it.
    Ensure(ConditionLatch),
    /// Clear the scope's durable latch (after a false reading or a mismatched fingerprint on a
    /// live true tick) when it still equals the snapshot entry observed before planning.
    Clear(ConditionLatch),
}

pub(super) const WATCH_LOST_GRACE_SECS: i64 = 30;
pub(super) const RESIDENT_RETRY_SECS: i64 = 5 * 60;
/// How long a stamped `fire-at` row's runner, or a fired one-shot condition's,
/// may hold no lock and record nothing before the pass dispatches the row again.
const FIRE_AT_RETRY_SECS: i64 = 5 * 60;
const WORKFLOW_TICK_SECS: i64 = 60;
const WORKFLOW_TICK_BACKSTOP_SECS: i64 = 5 * 60;
const BACKLOG_TICK_SECS: i64 = 60;
const SHELL_SAMPLE_SECS: i64 = 60;

/// Per-arming host state for a live shell's repeating status messages.
///
/// `window_cpu_ticks` sums positive sample-to-sample rises in the subtree's
/// CPU total (`last_cpu_ticks` to the current sample) within the current
/// status window and resets when a status is recorded as sent. The first
/// usable sample of a cache entry sets `last_cpu_ticks` and advances
/// `last_active_at` to at least `now` without adding to the window so a
/// rebuilt or late-sampled entry neither attributes pre-baseline CPU nor
/// claims idle time the host did not observe; a due running status built
/// without a prior baseline (or with zero elapsed seconds since
/// `last_active_at` and no CPU or output rise) emits
/// `ShellProcessState::RunningUnmeasured`. A fall when a child exits counts as
/// zero for that sample and rebases `last_cpu_ticks` downward so later rises
/// still count. On macOS, `sysinfo` exposes no waited-child CPU counter
/// (`child_cpu_ticks == 0`), so exited children are uncounted and reported CPU
/// there is a lower bound.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ShellStatusCache {
    armed_at: Timestamp,
    last_sample_at: Option<Timestamp>,
    last_sent_boundary: u64,
    last_status_at: Option<Timestamp>,
    last_cpu_ticks: Option<u64>,
    window_cpu_ticks: u64,
    last_active_at: Timestamp,
    stopped_since: Option<Timestamp>,
}

impl ShellStatusCache {
    fn new(armed_at: Timestamp) -> Self {
        Self {
            armed_at,
            last_sample_at: None,
            last_sent_boundary: 0,
            last_status_at: None,
            last_cpu_ticks: None,
            window_cpu_ticks: 0,
            last_active_at: armed_at,
            stopped_since: None,
        }
    }

    fn sample_due(&self, now: Timestamp) -> bool {
        self.last_sample_at
            .is_none_or(|last| now.duration_since(last).as_secs() >= SHELL_SAMPLE_SECS)
    }

    fn record_sample(
        &mut self,
        sample: Option<&crate::proc::ProcessSubtreeSample>,
        output_mtime: Option<Timestamp>,
        now: Timestamp,
        clk_tck: u64,
    ) {
        if let Some(sample) = sample {
            if let Some(prev) = self.last_cpu_ticks {
                let rise = sample.cpu_ticks.saturating_sub(prev);
                let prev_secs = self.window_cpu_ticks / clk_tck;
                self.window_cpu_ticks = self.window_cpu_ticks.saturating_add(rise);
                if self.window_cpu_ticks / clk_tck > prev_secs {
                    self.last_active_at = self.last_active_at.max(now);
                }
            } else {
                self.last_active_at = self.last_active_at.max(now);
            }
            self.last_cpu_ticks = Some(sample.cpu_ticks);
            if sample.all_stopped {
                self.stopped_since.get_or_insert(now);
            } else {
                self.stopped_since = None;
            }
        }
        if let Some(mtime) = output_mtime {
            self.last_active_at = self.last_active_at.max(mtime.min(now));
        }
        self.last_sample_at = Some(now);
    }

    fn record_sent(&mut self, boundary: u64, now: Timestamp) {
        self.last_sent_boundary = boundary;
        self.last_status_at = Some(now);
        self.window_cpu_ticks = 0;
    }

    fn build_status(
        &self,
        sample: Option<&crate::proc::ProcessSubtreeSample>,
        output_mtime: Option<Timestamp>,
        had_cpu_baseline: bool,
        now: Timestamp,
        clk_tck: u64,
    ) -> crate::harness::signal::ShellStatus {
        let output_grew_ago_secs =
            output_mtime.map(|mtime| now.duration_since(mtime).as_secs().max(0) as u64);
        let window_start = self.last_status_at.unwrap_or(self.armed_at);
        let output_grew_in_window = output_mtime.is_some_and(|mtime| mtime > window_start);
        let processes = sample.and_then(|sample| {
            if sample.live_count == 0 {
                return None;
            }
            let state = if sample.all_stopped {
                let stopped_for_secs = self
                    .stopped_since
                    .map_or(0, |since| now.duration_since(since).as_secs().max(0) as u64);
                crate::harness::signal::ShellProcessState::AllStopped { stopped_for_secs }
            } else if !had_cpu_baseline {
                crate::harness::signal::ShellProcessState::RunningUnmeasured
            } else {
                let cpu_secs = self.window_cpu_ticks / clk_tck;
                if cpu_secs == 0 && !output_grew_in_window {
                    let idle_secs = now.duration_since(self.last_active_at).as_secs().max(0) as u64;
                    if idle_secs == 0 {
                        crate::harness::signal::ShellProcessState::RunningUnmeasured
                    } else {
                        crate::harness::signal::ShellProcessState::Running {
                            cpu_secs: 0,
                            idle_for_secs: Some(idle_secs),
                        }
                    }
                } else {
                    crate::harness::signal::ShellProcessState::Running {
                        cpu_secs,
                        idle_for_secs: None,
                    }
                }
            };
            Some(crate::harness::signal::ShellProcessStatus {
                count: sample.live_count,
                state,
                deepest: sample.deepest.as_ref().map(|deepest| {
                    let single_line = crate::harness::signal::one_line(&deepest.command);
                    crate::harness::signal::ShellProcess {
                        command: crate::theme::fmt::command_preview(&single_line).into_owned(),
                        pid: deepest.pid,
                    }
                }),
            })
        });
        crate::harness::signal::ShellStatus {
            output_grew_ago_secs,
            processes,
        }
    }
}

struct ShellSampleRow {
    key: String,
    elapsed_ms: u64,
    boundary: u64,
    due: bool,
    watcher_pid: u32,
    entry: ShellStatusCache,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DueShellStatus {
    key: String,
    boundary: u64,
    elapsed_ms: u64,
    status: crate::harness::signal::ShellStatus,
}

#[expect(
    clippy::too_many_arguments,
    reason = "pure shell status planner takes test seams explicitly"
)]
fn plan_shell_statuses(
    tasks: &BTreeMap<String, LoadedTask>,
    arming_entries: &BTreeMap<String, Arming>,
    stored: &BTreeMap<String, ShellStatusCache>,
    now: Timestamp,
    clk_tck: u64,
    live_watcher: impl Fn(&str, &LoadedTask) -> Option<u32>,
    sample_subtrees: impl FnOnce(&[u32]) -> Option<BTreeMap<u32, crate::proc::ProcessSubtreeSample>>,
    output_mtime: impl Fn(&str, &LoadedTask) -> Option<Timestamp>,
) -> (Vec<DueShellStatus>, BTreeMap<String, ShellStatusCache>) {
    let clk_tck = clk_tck.max(1);
    let mut next_cache = BTreeMap::new();
    let mut to_sample = Vec::new();
    let mut sample_roots = BTreeSet::new();
    for (key, task) in tasks {
        if !task
            .trigger()
            .as_ref()
            .is_ok_and(|parsed| matches!(parsed.trigger, Trigger::Watch(_)))
        {
            continue;
        }
        let Some(meta) = task.entry().wait_meta.as_ref() else {
            continue;
        };
        let armed_at = meta.armed_at;
        let existing = stored
            .get(key)
            .filter(|cached| cached.armed_at == armed_at)
            .cloned();
        let live = ArmState::resolve(arming_entries.get(&task.key(key)), task.source(), now)
            == ArmState::Live;
        if !live {
            if let Some(cached) = existing {
                next_cache.insert(key.clone(), cached);
            }
            continue;
        }
        let Some(interval_secs) = task
            .entry()
            .timeout
            .as_deref()
            .and_then(|raw| crate::utils::time::parse_compact_duration(raw).ok())
            .map(|duration| duration.as_secs())
            .filter(|&secs| secs > 0)
        else {
            continue;
        };
        let Some(watcher_pid) = live_watcher(key, task) else {
            if let Some(cached) = existing {
                next_cache.insert(key.clone(), cached);
            }
            continue;
        };
        let elapsed_duration = now.duration_since(armed_at).max(jiff::SignedDuration::ZERO);
        let elapsed_secs = elapsed_duration.as_secs() as u64;
        let elapsed_ms = u64::try_from(elapsed_duration.as_millis()).unwrap_or(u64::MAX);
        let boundary = elapsed_secs / interval_secs;
        let entry = existing.unwrap_or_else(|| ShellStatusCache::new(armed_at));
        let due = boundary >= 1 && boundary > entry.last_sent_boundary;
        if !due && !entry.sample_due(now) {
            next_cache.insert(key.clone(), entry);
            continue;
        }
        sample_roots.insert(watcher_pid);
        to_sample.push(ShellSampleRow {
            key: key.clone(),
            elapsed_ms,
            boundary,
            due,
            watcher_pid,
            entry,
        });
    }
    let samples = if sample_roots.is_empty() {
        None
    } else {
        let roots: Vec<u32> = sample_roots.into_iter().collect();
        sample_subtrees(&roots)
    };
    let mut due_statuses = Vec::new();
    for ShellSampleRow {
        key,
        elapsed_ms,
        boundary,
        due,
        watcher_pid,
        mut entry,
    } in to_sample
    {
        let sample = samples.as_ref().and_then(|map| map.get(&watcher_pid));
        let output_mtime = output_mtime(&key, &tasks[&key]);
        let had_cpu_baseline = entry.last_cpu_ticks.is_some();
        entry.record_sample(sample, output_mtime, now, clk_tck);
        if due {
            due_statuses.push(DueShellStatus {
                key: key.clone(),
                boundary,
                elapsed_ms,
                status: entry.build_status(sample, output_mtime, had_cpu_baseline, now, clk_tck),
            });
        }
        next_cache.insert(key, entry);
    }
    (due_statuses, next_cache)
}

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
    // A tuple of strings is always JSON-serializable; unlike concatenation, it cannot collide with
    // another pair.
    serde_json::to_string(&(name, checkout.to_string_lossy())).expect("string tuple serializes")
}

/// The key a task's runtime stamps (`loop-fire.json`, `loop-when.json`, `loop-check-ins.json`,
/// `loop-watch-recovery.json`) sit under: its task id once its record is bound, else its name,
/// joined with the firing checkout of an `each_worktree` fire.
pub(super) fn stamp_key(
    records: &TaskRecords,
    key: &str,
    name: &str,
    checkout: Option<&Path>,
) -> String {
    let base = records
        .live(key)
        .map_or_else(|| name.to_owned(), |(id, _)| id.to_string());
    checkout.map_or_else(|| base.clone(), |checkout| scope_key(&base, checkout))
}

/// A task's stamp under its [`stamp_key`], else under its name: what an older RimZ, or this one
/// before the task was bound, wrote.
pub(super) fn stamped_by_key<'a, T>(
    stamps: &'a BTreeMap<String, T>,
    records: &TaskRecords,
    key: &str,
    name: &str,
    checkout: Option<&Path>,
) -> Option<&'a T> {
    stamps
        .get(&stamp_key(records, key, name, checkout))
        .or_else(|| match checkout {
            Some(checkout) => stamps.get(&scope_key(name, checkout)),
            None => stamps.get(name),
        })
}

pub(super) fn stamped<'a, T>(
    stamps: &'a BTreeMap<String, T>,
    records: &TaskRecords,
    task: &LoadedTask,
    name: &str,
    checkout: Option<&Path>,
) -> Option<&'a T> {
    stamped_by_key(stamps, records, &task.key(name), name, checkout)
}

struct ScopedTasks {
    active: BTreeMap<String, ScopedTask>,
    held_cron: BTreeMap<String, ScopedTask>,
}

fn is_cron_task(task: &LoadedTask) -> bool {
    task.trigger().as_ref().is_ok_and(|parsed| {
        matches!(
            parsed.trigger,
            Trigger::Schedule(ref schedule)
                if matches!(schedule.schedule, super::Schedule::Cron(_))
        )
    })
}

fn scoped_tasks(
    tasks: &BTreeMap<String, LoadedTask>,
    records: &TaskRecords,
    owned: &[PathBuf],
) -> ScopedTasks {
    let mut active = BTreeMap::new();
    let mut held_cron = BTreeMap::new();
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
            let scope_key = stamp_key(records, &key, name, checkout.as_deref());
            let scope = ScopedTask {
                name: name.clone(),
                checkout,
                task: task.clone(),
            };
            if let Some(mark) = records.launched(entry, &key, &launched_in) {
                if !is_cron_task(task) {
                    continue;
                }
                if planner_holds(mark) {
                    held_cron.insert(scope_key, scope);
                    continue;
                }
            }
            active.insert(scope_key, scope);
        }
    }
    ScopedTasks { active, held_cron }
}

fn planner_holds(mark: &FireMark) -> bool {
    mark.result.is_some() || mark.run.is_some() || mark.launching()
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

fn spawn_settle(runtime: &RuntimePaths, project_root: &Path, now: Timestamp, host: LoopRunHost) {
    spawn_settle_with(
        runtime,
        now,
        || super::run_log::has_open_fires(project_root),
        || {
            if cfg!(test) {
                return;
            }
            let args: Vec<OsString> = vec![
                "--root".into(),
                project_root.as_os_str().into(),
                "loop".into(),
                "settle".into(),
            ];
            let (program, args) =
                loop_run_command(host, &crate::proc::rimz_exe(), &args, "loop settle");
            let spawned = if host == LoopRunHost::Detached {
                crate::child_process::spawn_detached_rimz(runtime, &args, "loop-settle")
                    .map(|()| None)
            } else {
                crate::child_process::spawn_detached_program(
                    &program,
                    &args,
                    runtime,
                    "loop-settle",
                )
            };
            match spawned {
                Ok(Some(pid)) if host == LoopRunHost::TransientScope => {
                    wait_for_scope(pid, "loop settle");
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(%error, "loop tick could not spawn the settle pass"),
            }
        },
    );
}

fn spawn_settle_with(
    runtime: &RuntimePaths,
    now: Timestamp,
    has_open_fires: impl FnOnce() -> bool,
    spawn: impl FnOnce(),
) {
    let path = runtime.lane_path("loop-settle.json");
    let last: Option<Timestamp> = crate::disk::atomic::read_json_cache(&path);
    if last.is_some_and(|last| now.duration_since(last).as_secs() < WORKFLOW_TICK_SECS) {
        return;
    }
    if let Err(error) = write_temp_then_rename_cache(&path, &Some(now)) {
        tracing::warn!(%error, "loop tick could not publish the settle pace");
        return;
    }
    if !has_open_fires() {
        return;
    }
    spawn();
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum WorkflowTickEntry {
    Full {
        at: Timestamp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed: Option<WorkflowObserved>,
    },
    Legacy(Timestamp),
}

impl WorkflowTickEntry {
    fn at(&self) -> Timestamp {
        match self {
            Self::Full { at, .. } | Self::Legacy(at) => *at,
        }
    }

    fn observed(&self) -> Option<&WorkflowObserved> {
        match self {
            Self::Full { observed, .. } => observed.as_ref(),
            Self::Legacy(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct WorkflowObserved {
    record: crate::disk::parse_cache::FileStamp,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    launches: Vec<ObservedLaunch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    boards: Vec<ObservedBoard>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    processes: Vec<ObservedProcess>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ObservedLaunch {
    step: u64,
    attempt: u32,
    run_id: crate::ids::RunId,
    alive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ObservedBoard {
    step: u64,
    attempt: u32,
    stage: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ObservedProcess {
    step: u64,
    attempt: u32,
    alive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child_alive: Option<bool>,
}

type PinnedStepRuns = BTreeMap<(u64, u32), Vec<usize>>;

struct PinnedRuns {
    listing: crate::store::run::RunListing,
    by_pin: BTreeMap<crate::ids::WorkflowRunId, PinnedStepRuns>,
}

impl PinnedRuns {
    fn load(runs_dir: &Path) -> Option<Self> {
        let listing = match crate::store::run::listing(runs_dir) {
            Ok(runs) => runs,
            Err(error) => {
                tracing::warn!(%error, "workflow tick could not read supervised runs");
                return None;
            }
        };
        let mut by_pin: BTreeMap<crate::ids::WorkflowRunId, PinnedStepRuns> = BTreeMap::new();
        for (idx, run) in listing.iter().enumerate() {
            if let Some(pin) = run.workflow_step.as_ref() {
                by_pin
                    .entry(pin.run.clone())
                    .or_default()
                    .entry((pin.step, pin.attempt))
                    .or_default()
                    .push(idx);
            }
        }
        Some(Self { listing, by_pin })
    }

    fn for_step(
        &self,
        run: &crate::ids::WorkflowRunId,
        step: &crate::store::workflow_run::OpenStep,
    ) -> impl Iterator<Item = &crate::store::run::RunRecord> {
        self.by_pin
            .get(run)
            .and_then(|steps| steps.get(&(step.number, step.attempt)))
            .into_iter()
            .flat_map(|indices| indices.iter().map(|&idx| &self.listing[idx]))
    }
}

fn team_covered_by_timer(
    record: &crate::store::workflow_run::Record,
    step: &crate::store::workflow_run::OpenStep,
) -> bool {
    if step.expires.is_some()
        || step.paused.is_some()
        || record.bounds.expires.is_some()
        || record.bounds.paused.is_some()
    {
        return true;
    }
    let mut parent = step.parent;
    let mut depth = 0;
    while let Some(number) = parent {
        if depth >= record.open.len() {
            break;
        }
        let Some(enclosing) = record.open.get(&number) else {
            break;
        };
        if enclosing.block == crate::harness::block::BlockName::Workflow.as_str()
            && (enclosing.expires.is_some() || enclosing.paused.is_some())
        {
            return true;
        }
        parent = enclosing.parent;
        depth += 1;
    }
    false
}

fn needs_minute_tick(record: &crate::store::workflow_run::Record) -> bool {
    record.ended.is_some()
        || !record.owed.is_empty()
        || record.open.is_empty()
        || record
            .covered
            .is_some_and(|covered| covered != record.log.lines)
        || record.open.values().any(|step| match step.work {
            crate::store::workflow_run::Work::Due
            | crate::store::workflow_run::Work::Held { .. }
            | crate::store::workflow_run::Work::Watch => true,
            crate::store::workflow_run::Work::Launch { .. }
                if step.block == crate::harness::block::BlockName::Team.as_str() =>
            {
                team_covered_by_timer(record, step)
            }
            _ => false,
        })
}

fn process_alive(process: &crate::store::workflow_run::Process) -> bool {
    crate::proc::process_liveness(process.pid, process.start.as_deref())
        != crate::proc::ProcessLiveness::Dead
}

fn observe_workflow_run(
    record: &crate::store::workflow_run::Record,
    record_stamp: crate::disk::parse_cache::FileStamp,
    state: &StatePaths,
    pinned_cache: &mut Option<Option<PinnedRuns>>,
) -> Option<WorkflowObserved> {
    let mut launches = Vec::new();
    let mut boards = Vec::new();
    let mut processes = Vec::new();
    let has_launch = record.ended.is_none()
        && record.open.values().any(|step| {
            matches!(
                step.work,
                crate::store::workflow_run::Work::Launch { .. }
                    | crate::store::workflow_run::Work::Starting { .. }
            )
        });
    if has_launch {
        let pinned = pinned_cache
            .get_or_insert_with(|| PinnedRuns::load(&state.runs_dir))
            .as_ref()?;
        for step in record.open.values() {
            if !matches!(
                step.work,
                crate::store::workflow_run::Work::Launch { .. }
                    | crate::store::workflow_run::Work::Starting { .. }
            ) {
                continue;
            }
            let mut leader_worktree = None;
            for run in pinned.for_step(&record.id, step) {
                if leader_worktree.is_none() {
                    leader_worktree = Some(run.worktree_path.as_path());
                }
                launches.push(ObservedLaunch {
                    step: step.number,
                    attempt: step.attempt,
                    run_id: run.run_id.clone(),
                    alive: !run.status.is_terminal(),
                });
            }
            if step.block == crate::harness::block::BlockName::Team.as_str()
                && matches!(step.work, crate::store::workflow_run::Work::Launch { .. })
                && let Some(worktree) = leader_worktree
            {
                let stage = crate::harness::scratch::board_stage(worktree).map(|stage| stage.name);
                boards.push(ObservedBoard {
                    step: step.number,
                    attempt: step.attempt,
                    stage,
                });
            }
        }
        launches.sort_by(|a, b| {
            (a.step, a.attempt, a.run_id.as_str(), a.alive).cmp(&(
                b.step,
                b.attempt,
                b.run_id.as_str(),
                b.alive,
            ))
        });
    }
    if record.ended.is_none() {
        for step in record.open.values() {
            match &step.work {
                crate::store::workflow_run::Work::Command { host, child, .. } => {
                    processes.push(ObservedProcess {
                        step: step.number,
                        attempt: step.attempt,
                        alive: process_alive(host),
                        child_alive: child.as_ref().map(process_alive),
                    });
                }
                crate::store::workflow_run::Work::Starting { starter } => {
                    processes.push(ObservedProcess {
                        step: step.number,
                        attempt: step.attempt,
                        alive: process_alive(starter),
                        child_alive: None,
                    });
                }
                _ => {}
            }
        }
    }
    Some(WorkflowObserved {
        record: record_stamp,
        launches,
        boards,
        processes,
    })
}

fn collect_due_workflows(
    runtime: &RuntimePaths,
    project_root: &Path,
    now: Timestamp,
) -> Vec<crate::ids::WorkflowRunId> {
    let (state, records, record_stamps) = match StatePaths::for_project_root(project_root)
        .map_err(|error| error.to_string())
        .and_then(|state| {
            let (records, record_stamps) = crate::store::workflow_run::listing_stamped(&state)
                .map_err(|error| error.to_string())?;
            Ok((state, records, record_stamps))
        }) {
        Ok(loaded) => loaded,
        Err(error) => {
            tracing::warn!(%error, "workflow tick could not read runs");
            return Vec::new();
        }
    };
    let path = runtime.lane_path("workflow-tick.json");
    let previous: BTreeMap<crate::ids::WorkflowRunId, WorkflowTickEntry> =
        crate::disk::atomic::read_json_cache(&path);
    let mut pinned_cache: Option<Option<PinnedRuns>> = None;
    let mut stamps = BTreeMap::new();
    let mut due = Vec::new();
    for (record, &record_stamp) in records.iter().zip(record_stamps.iter()) {
        if !record.needs_tick() {
            continue;
        }
        let prior = previous.get(&record.id);
        let last = prior.map(WorkflowTickEntry::at);
        let minute_tick = needs_minute_tick(record);
        let paced =
            last.is_none_or(|last| now.duration_since(last).as_secs() >= WORKFLOW_TICK_SECS);
        let mut observed = None;
        let observed_changed = if paced && last.is_some() && !minute_tick {
            observed = observe_workflow_run(record, record_stamp, &state, &mut pinned_cache);
            observed.is_none() || prior.and_then(WorkflowTickEntry::observed) != observed.as_ref()
        } else {
            false
        };
        if script_run_due(record, last, minute_tick, observed_changed, now) {
            let observed = if minute_tick {
                None
            } else {
                observed.or_else(|| {
                    observe_workflow_run(record, record_stamp, &state, &mut pinned_cache)
                })
            };
            stamps.insert(
                record.id.clone(),
                WorkflowTickEntry::Full { at: now, observed },
            );
            due.push(record.id.clone());
        } else if let Some(prior) = prior {
            stamps.insert(record.id.clone(), prior.clone());
        }
    }
    if stamps == previous {
        return Vec::new();
    }
    if let Err(error) = write_temp_then_rename_cache(&path, &stamps) {
        tracing::warn!(%error, "workflow tick could not publish pace cache");
        return Vec::new();
    }
    due
}

fn tick_workflows(runtime: &RuntimePaths, project_root: &Path, now: Timestamp, host: LoopRunHost) {
    let due = collect_due_workflows(runtime, project_root, now);
    for id in due {
        if cfg!(test) {
            continue;
        }
        spawn_workflow_advance(runtime, project_root, &id, host);
    }
}

fn script_run_due(
    record: &crate::store::workflow_run::Record,
    last: Option<Timestamp>,
    minute_tick: bool,
    observed_changed: bool,
    now: Timestamp,
) -> bool {
    let elapsed = last.map(|last| now.duration_since(last).as_secs());
    let paced = elapsed.is_none_or(|secs| secs >= WORKFLOW_TICK_SECS);
    if paced {
        let backstop = elapsed.is_none_or(|secs| secs >= WORKFLOW_TICK_BACKSTOP_SECS);
        if minute_tick || backstop || observed_changed {
            return true;
        }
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
    let (owned, owned_ok) = match tasks
        .values()
        .find(|task| task.entry().each_worktree)
        .map(|task| {
            crate::worktree::discover_owned_cached(
                project_root.unwrap_or(&task.entry().resolved_root()),
            )
        })
        .transpose()
    {
        Ok(Some(worktrees)) => (
            worktrees
                .into_iter()
                .map(|worktree| worktree.marker.worktree_path)
                .collect::<Vec<_>>(),
            true,
        ),
        Ok(None) => (Vec::new(), false),
        Err(error) => {
            tracing::warn!(%error, "enumerating loop worktrees");
            (Vec::new(), false)
        }
    };
    let mut stale_checkout_clears = Vec::new();
    if owned_ok {
        let owned_keys: BTreeSet<String> = owned
            .iter()
            .map(|checkout| {
                task_record::checkout_key(Some(&crate::utils::path::normalize_path_lexical(
                    checkout,
                )))
            })
            .collect();
        for (name, task) in &tasks {
            if !task.entry().each_worktree
                || !task
                    .trigger()
                    .as_ref()
                    .is_ok_and(|parsed| matches!(parsed.trigger, Trigger::Condition { .. }))
            {
                continue;
            }
            let Some((_, record)) = records.live(&task.key(name)) else {
                continue;
            };
            if ArmState::resolve(record.arming.as_ref(), task.source(), now.timestamp())
                != ArmState::Live
            {
                continue;
            }
            for (checkout, latch) in &record.condition_latches {
                if !checkout.is_empty()
                    && !owned_keys.contains(checkout)
                    && task_record::checkout_gone(Path::new(checkout))
                {
                    stale_checkout_clears.push((
                        task.binding(name),
                        checkout.clone(),
                        latch.clone(),
                    ));
                }
            }
        }
    }
    let ScopedTasks {
        active: scoped,
        held_cron,
    } = scoped_tasks(&tasks, &records, &owned);
    let stamps = read_state(&path);
    let stored_when = last_when_states(runtime);
    let stored_check_ins: BTreeMap<String, Timestamp> =
        crate::disk::atomic::read_json_cache(&check_in_path(runtime));
    let stored_watch_recoveries: BTreeMap<String, Timestamp> =
        crate::disk::atomic::read_json_cache(&watch_recovery_path(runtime));
    let stored_shell_statuses: BTreeMap<String, ShellStatusCache> =
        crate::disk::atomic::read_json_cache(&shell_status_path(runtime));
    let mut state = BTreeMap::new();
    let mut when_states = BTreeMap::new();
    let mut durable_latches = BTreeMap::new();
    let mut sent_check_ins = BTreeMap::new();
    let mut watch_recoveries = BTreeMap::new();
    let mut shell_statuses = BTreeMap::new();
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
        if let Some(status) = stamped(&stored_shell_statuses, &records, task, name, checkout) {
            shell_statuses.insert(key.clone(), status.clone());
        }
        if let Some((_, record)) = records.live(&task.key(name)) {
            if let Some(entry) = record.arming {
                arming.insert(task.key(key), entry);
            }
            if let Some(latch) = record
                .condition_latches
                .get(&task_record::checkout_key(checkout))
            {
                durable_latches.insert(key.clone(), latch.clone());
            }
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
                        && latched(task, when_states.get(*name), durable_latches.get(*name))))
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
                        && latched(task, when_states.get(name), durable_latches.get(name))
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
    let (mut actions, mut next_state, mut next_when, mut latch_changes) = plan(
        &tasks,
        &state,
        &arming,
        now,
        &when_states,
        &durable_latches,
        &verdicts,
        &lost_runners,
    );
    for (key, scope) in &held_cron {
        if let Some(stamp) = stamped(
            &stamps,
            &records,
            &scope.task,
            &scope.name,
            scope.checkout.as_deref(),
        ) {
            next_state.insert(key.clone(), *stamp);
        }
    }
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
            restore(&mut next_state, &state, name);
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
            !(matches!(action, Action::Fire | Action::Expire)
                && tasks[name]
                    .trigger()
                    .as_ref()
                    .is_ok_and(|parsed| matches!(parsed.trigger, Trigger::Condition { .. })))
        });
        latch_changes.clear();
    }
    if !latch_changes.is_empty() || !stale_checkout_clears.is_empty() {
        match apply_latch_changes(&scoped, &latch_changes, &stale_checkout_clears) {
            Ok(dropped_claims) => {
                if !dropped_claims.is_empty() {
                    actions.retain(|(name, action)| {
                        !(matches!(action, Action::Fire | Action::Expire)
                            && dropped_claims.contains(name))
                    });
                }
                for (name, change) in &latch_changes {
                    if matches!(change, LatchChange::Clear(_)) {
                        durable_latches.remove(name);
                    }
                }
            }
            Err(err) => {
                tracing::warn!(workspace = %runtime.workspace_id, error = %err, "sidebar: failed to record loop condition latch");
                actions.retain(|(name, action)| {
                    !(matches!(action, Action::Fire | Action::Expire)
                        && latch_changes.contains_key(name))
                });
                let mut when_reverted = false;
                let mut state_reverted = false;
                for name in latch_changes.keys() {
                    when_reverted |= restore(&mut next_when, &when_states, name);
                    state_reverted |= restore(&mut next_state, &state, name);
                }
                if when_reverted
                    && let Err(err) =
                        write_temp_then_rename_cache(&when_state_path(runtime), &next_when)
                {
                    tracing::warn!(workspace = %runtime.workspace_id, error = %err, "sidebar: failed to revert loop condition state after latch write failure");
                }
                if state_reverted && let Err(err) = write_temp_then_rename_cache(&path, &next_state)
                {
                    tracing::warn!(workspace = %runtime.workspace_id, error = %err, "sidebar: failed to revert loop fire state after latch write failure");
                }
            }
        }
    }
    let (due_check_ins, mut sent) = check_ins(
        &tasks,
        &verdicts,
        &arming,
        &next_when,
        &durable_latches,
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
    let (due_shell_statuses, mut next_shell_statuses) = plan_shell_statuses(
        &tasks,
        &arming,
        &shell_statuses,
        now.timestamp(),
        crate::proc::clk_tck(),
        |key, task| {
            (!lost_runners.contains(key)
                && recorded_watch_verdict(task, &scoped[key].name).is_none())
            .then(|| watcher_pid_for(task, &scoped[key].name))
            .flatten()
        },
        crate::proc::sample_subtrees,
        |key, task| output_mtime_for(task, &scoped[key].name),
    );
    for due in due_shell_statuses {
        let name = &scoped[&due.key].name;
        let Some(signal) = shell_status_signal(&tasks[&due.key], name, due.elapsed_ms, due.status)
        else {
            continue;
        };
        if spawn_loop_run(
            runtime,
            &tasks[&due.key],
            project_root,
            name,
            Some((&signal, Timestamp::now())),
            None,
            None,
            host,
        ) == LaunchOutcome::Started
        {
            fired.push(name.clone());
            if let Some(entry) = next_shell_statuses.get_mut(&due.key) {
                entry.record_sent(due.boundary, now.timestamp());
            }
        }
    }
    if next_shell_statuses != stored_shell_statuses
        && let Err(err) =
            write_temp_then_rename_cache(&shell_status_path(runtime), &next_shell_statuses)
    {
        tracing::warn!(workspace = %runtime.workspace_id, error = %err, "sidebar: failed to record shell status state");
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
            shell_status: None,
        }),
    })
}

fn shell_status_signal(
    task: &LoadedTask,
    name: &str,
    elapsed_ms: u64,
    status: crate::harness::signal::ShellStatus,
) -> Option<Signal> {
    let signal_name = match format!("shell.{name}").parse() {
        Ok(signal_name) => signal_name,
        Err(err) => {
            tracing::debug!(task = %name, error = %err, "shell status with invalid signal name skipped");
            return None;
        }
    };
    let paths = StatePaths::for_project_root(&task.entry().resolved_root()).ok()?;
    let path = super::signal::wait_output_path(&paths, name, task.entry());
    let mut watch = crate::harness::signal::WatchOutcome::measured(
        WatchVerdict::Running { elapsed_ms },
        String::new(),
        &path,
    );
    watch.shell_status = Some(status);
    Some(Signal {
        name: signal_name,
        payload: serde_json::Map::new(),
        source: crate::store::event::SignalSource::Watch,
        watch: Some(watch),
    })
}

fn watcher_pid_for(task: &LoadedTask, name: &str) -> Option<u32> {
    let state = StatePaths::for_project_root(&task.entry().resolved_root()).ok()?;
    let runtime = RuntimePaths::for_state(&state).ok()?;
    super::signal::watcher_info(&runtime, name)
        .ok()
        .flatten()
        .map(|info| info.pid)
}

fn output_mtime_for(task: &LoadedTask, name: &str) -> Option<Timestamp> {
    let paths = StatePaths::for_project_root(&task.entry().resolved_root()).ok()?;
    let path = super::signal::wait_output_path(&paths, name, task.entry());
    let metadata = std::fs::metadata(&path).ok()?;
    if metadata.len() == 0 {
        return None;
    }
    metadata
        .modified()
        .ok()
        .and_then(|t| Timestamp::try_from(t).ok())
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

/// Put `key`'s entry in `next` back to what `previous` holds; whether that changed `next`.
fn restore<V: Clone + PartialEq>(
    next: &mut BTreeMap<String, V>,
    previous: &BTreeMap<String, V>,
    key: &str,
) -> bool {
    let before = previous.get(key);
    if next.get(key) == before {
        return false;
    }
    match before {
        Some(value) => next.insert(key.to_owned(), value.clone()),
        None => next.remove(key),
    };
    true
}

/// Apply planned durable condition-latch transitions under `loops/tasks.lock`, re-reading the
/// task record inside the lock. Returns the scoped keys whose fresh `Claim` found the same
/// fingerprint already latched there, so the caller drops those fires.
fn apply_latch_changes(
    scoped: &BTreeMap<String, ScopedTask>,
    changes: &BTreeMap<String, LatchChange>,
    stale_checkouts: &[(task_record::Binding, String, ConditionLatch)],
) -> Result<BTreeSet<String>, task_record_store::TaskStoreErr> {
    task_record_store::mutate(|records| {
        let mut dropped_claims = BTreeSet::new();
        for (key, change) in changes {
            let scope = &scoped[key];
            let binding = scope.task.binding(&scope.name);
            let ck = task_record::checkout_key(scope.checkout.as_deref());
            match change {
                LatchChange::Claim(fp) | LatchChange::Ensure(fp) => {
                    if records
                        .live(&binding.key())
                        .and_then(|(_, record)| record.condition_latches.get(&ck))
                        == Some(fp)
                    {
                        if matches!(change, LatchChange::Claim(_)) {
                            dropped_claims.insert(key.clone());
                        }
                        continue;
                    }
                    let (_, record) = records.bind(&binding);
                    record.condition_latches.insert(ck, fp.clone());
                }
                LatchChange::Clear(expected) => {
                    if let Some(record) = records.live_mut(&binding.key())
                        && record.condition_latches.get(&ck) == Some(expected)
                    {
                        record.condition_latches.remove(&ck);
                    }
                }
            }
        }
        for (binding, checkout, expected) in stale_checkouts {
            if let Some(record) = records.live_mut(&binding.key())
                && record.condition_latches.get(checkout) == Some(expected)
                && task_record::checkout_gone(Path::new(checkout))
            {
                record.condition_latches.remove(checkout);
            }
        }
        dropped_claims
    })
}

type PlannedTasks = (
    Vec<(String, Action)>,
    BTreeMap<String, Timestamp>,
    BTreeMap<String, WhenState>,
    BTreeMap<String, LatchChange>,
);

#[expect(
    clippy::too_many_arguments,
    reason = "pure task planner takes each input map explicitly"
)]
fn plan(
    tasks: &BTreeMap<String, LoadedTask>,
    state: &BTreeMap<String, Timestamp>,
    arming_entries: &BTreeMap<String, Arming>,
    now: &ZonedDateTime,
    when_states: &BTreeMap<String, WhenState>,
    durable_latches: &BTreeMap<String, ConditionLatch>,
    verdicts: &BTreeMap<String, Verdict>,
    lost_runners: &BTreeSet<String>,
) -> PlannedTasks {
    let mut actions = Vec::new();
    let mut next_state = BTreeMap::new();
    let mut next_when = BTreeMap::new();
    let mut latch_changes = BTreeMap::new();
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
                if let Trigger::Condition { expr, hold } = &parsed.trigger
                    && let Some(state) = when_states.get(name)
                {
                    next_when.insert(name.clone(), state.clone());
                    let fp = ConditionLatch::of(expr, *hold, &task.entry().run_dir());
                    if state.fired
                        && state.matches_condition(expr, *hold, &fp.run_dir)
                        && durable_latches.get(name) != Some(&fp)
                    {
                        latch_changes.insert(name.clone(), LatchChange::Ensure(fp));
                    }
                }
            }
            Some(last_fire) if matches!(parsed.trigger, Trigger::Condition { .. }) => {
                next_state.insert(name.clone(), last_fire);
                let Trigger::Condition { expr, hold } = &parsed.trigger else {
                    // The match guard admits only condition triggers.
                    unreachable!("condition arm")
                };
                let fp = ConditionLatch::of(expr, *hold, &task.entry().run_dir());
                let durable_matches = durable_latches.get(name) == Some(&fp);
                let already_latched =
                    latched(task, when_states.get(name), durable_latches.get(name));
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
                    && (!already_latched || lost_runners.contains(name))
                {
                    actions.push((name.clone(), Action::Expire));
                    next_state.insert(name.clone(), now.timestamp());
                    next_when.insert(
                        name.clone(),
                        WhenState {
                            fingerprint: Some((fp.when.clone(), fp.hold, fp.run_dir.clone())),
                            since: now.timestamp(),
                            fired: true,
                        },
                    );
                    if !already_latched {
                        latch_changes.insert(name.clone(), LatchChange::Claim(fp));
                    } else if !durable_matches {
                        latch_changes.insert(name.clone(), LatchChange::Ensure(fp));
                    }
                    continue;
                }
                match verdicts.get(name).map(|verdict| verdict.truth) {
                    Some(Some(true)) => {}
                    // Unknown holds: no fire, and the clock and latch are neither started nor
                    // dropped, whatever key is unread. An expired watch's latch holds on unmet
                    // too, so its timeout wakes once.
                    truth @ (Some(None) | Some(Some(false)) | None) => {
                        if truth == Some(None) || expired {
                            if let Some(state) = when_states.get(name) {
                                next_when.insert(name.clone(), state.clone());
                                if state.fired
                                    && state.matches_condition(expr, *hold, &fp.run_dir)
                                    && !durable_matches
                                {
                                    latch_changes.insert(name.clone(), LatchChange::Ensure(fp));
                                }
                            }
                        } else if truth == Some(Some(false))
                            && let Some(existing) = durable_latches.get(name)
                        {
                            latch_changes
                                .insert(name.clone(), LatchChange::Clear(existing.clone()));
                        }
                        continue;
                    }
                }
                let fingerprint = Some((fp.when.clone(), fp.hold, fp.run_dir.clone()));
                let mut state = when_states
                    .get(name)
                    .filter(|state| state.matches_condition(expr, *hold, &fp.run_dir))
                    .cloned()
                    .unwrap_or(WhenState {
                        fingerprint,
                        since: now.timestamp(),
                        fired: false,
                    });
                if durable_matches {
                    state.fired = true;
                }
                let was_fired = state.fired;
                let elapsed =
                    u128::try_from(now.timestamp().duration_since(state.since).as_millis())
                        .unwrap_or(0);
                let retry_due = if task.entry().dedupes_checkout() {
                    now.timestamp().duration_since(last_fire).as_secs() >= RESIDENT_RETRY_SECS
                } else {
                    once_condition_retry_due(task, last_fire, now.timestamp())
                        && lost_runners.contains(name)
                };
                if (!was_fired || retry_due)
                    && elapsed >= hold.map_or(0, |duration| duration.as_millis())
                {
                    actions.push((name.clone(), Action::Fire));
                    next_state.insert(name.clone(), now.timestamp());
                    state.fired = true;
                    if !was_fired {
                        latch_changes.insert(name.clone(), LatchChange::Claim(fp));
                    } else if !durable_matches {
                        latch_changes.insert(name.clone(), LatchChange::Ensure(fp));
                    }
                } else if was_fired && !durable_matches {
                    // Upgrade path: cache holds fired=true with no matching durable latch yet;
                    // persist the latch without firing again.
                    latch_changes.insert(name.clone(), LatchChange::Ensure(fp));
                } else if !durable_matches && let Some(existing) = durable_latches.get(name) {
                    // Stale durable latch from a prior definition: clear it so reverting back to
                    // the old definition before the new hold elapses cannot revive the old latch.
                    latch_changes.insert(name.clone(), LatchChange::Clear(existing.clone()));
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
    (actions, next_state, next_when, latch_changes)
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
    durable_latches: &BTreeMap<String, ConditionLatch>,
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
        if unmet
            && live
            && !latched(task, when_states.get(name), durable_latches.get(name))
            && elapsed >= check_in
        {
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

/// Whether a condition row's latch is fired for its current condition, in either the runtime
/// cache or the durable task record.
pub(super) fn condition_latched(
    expr: &when::WhenExpr,
    hold: Option<std::time::Duration>,
    run_dir: &Path,
    state: Option<&WhenState>,
    durable: Option<&ConditionLatch>,
) -> bool {
    let cache_fired =
        state.is_some_and(|state| state.fired && state.matches_condition(expr, hold, run_dir));
    cache_fired || durable == Some(&ConditionLatch::of(expr, hold, run_dir))
}

fn latched(task: &LoadedTask, state: Option<&WhenState>, durable: Option<&ConditionLatch>) -> bool {
    let Ok(parsed) = task.trigger() else {
        return false;
    };
    let Trigger::Condition { expr, hold } = &parsed.trigger else {
        return false;
    };
    condition_latched(expr, *hold, &task.entry().run_dir(), state, durable)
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
    let catalog = TaskCatalog::load_lenient(project_root);
    let mut tasks = workspace_visible_tasks(&catalog, runtime);
    tasks.retain(|_, task| !task.is_held());
    for (name, task) in catalog.shadowed_watch_tasks() {
        if WorkspaceId::from_project_root(&task.entry().resolved_root()) == runtime.workspace_id {
            tasks.entry(name.to_owned()).or_insert_with(|| task.clone());
        }
    }
    tasks
}

pub(super) fn workspace_visible_tasks(
    catalog: &TaskCatalog,
    runtime: &RuntimePaths,
) -> BTreeMap<String, LoadedTask> {
    workspace_tasks(catalog.visible().clone(), &runtime.workspace_id)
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

/// Host-observed process sampling and repeating boundary state for live shell rows.
fn shell_status_path(runtime: &RuntimePaths) -> PathBuf {
    runtime.lane_path("loop-shell-status.json")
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
                .is_some_and(planner_holds)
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
    spawn_on_host(runtime, &args, name, "loop-drain", host)
}

pub(crate) fn spawn_on_host(
    runtime: &RuntimePaths,
    args: &[OsString],
    name: &str,
    label: &'static str,
    host: LoopRunHost,
) -> std::io::Result<()> {
    if host == LoopRunHost::Detached {
        return crate::child_process::spawn_detached_rimz(runtime, args, label);
    }
    let (program, args) = loop_run_command(host, &crate::proc::rimz_exe(), args, name);
    if let Some(pid) =
        crate::child_process::spawn_detached_program(&program, &args, runtime, label)?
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
            crate::proc::process_liveness(pid, None) == crate::proc::ProcessLiveness::Live,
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
    let mut command = crate::child_process::command(crate::proc::rimz_exe());
    crate::child_process::anchor_detached_command(&mut command, runtime)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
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
