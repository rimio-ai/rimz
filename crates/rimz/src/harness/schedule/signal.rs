//! Signal emission, loop watchers, and in-process firing; the vocabulary they carry lives in
//! `harness::signal`.

mod team;
pub mod workflow;
pub(crate) use team::team_lifecycle_signals;

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek};

use anyhow::Context;
use serde_json::{Map, Value};

use super::arming;
use super::catalog::TaskCatalog;
use super::run_log::check_record;
use crate::RuntimePaths;
use crate::WorkspaceId;
use crate::config::{TaskEntry, WatchSpec};
use crate::disk::lease;
use crate::disk::paths::StatePaths;
use crate::harness::check_run::{CheckEcho, WAIT_TAIL_CAP, WatchDeadline, run_command};
use crate::harness::schedule::run_control::RunLockInfo;
use crate::harness::signal::{Signal, SignalResolution, WatchOutcome, WatchVerdict};
use crate::store::Store;
use crate::store::event::SignalSource;
use crate::workspace::ResolvedWorkspace;
use std::path::{Path, PathBuf};

/// Host path of wait `name`'s output, in its arming agent's `out/` directory.
pub(super) fn wait_output_path(paths: &StatePaths, name: &str, entry: &TaskEntry) -> PathBuf {
    let reader = entry
        .wait_meta
        .as_ref()
        .and_then(|meta| meta.reader.as_deref());
    paths.out_reader_dir(reader).join(format!("{name}.output"))
}

/// Directory of wait `name`'s per-wait sidecars (`context.json`, `verdict.json`), beside its
/// output file and named by its stem, so what collects the output collects them too.
fn wait_context_dir(output: &Path) -> PathBuf {
    output.with_extension("")
}

/// Publish a shell's `input` as `{ "input": … }` in its `context.json`, or clear sidecars
/// (`context.json`, `verdict.json`) that an earlier wait reusing the name left there.
pub(super) fn publish_wait_context(
    paths: &StatePaths,
    name: &str,
    entry: &TaskEntry,
    input: Option<&Map<String, Value>>,
) -> std::io::Result<()> {
    let dir = wait_context_dir(&wait_output_path(paths, name, entry));
    match std::fs::remove_dir_all(&dir) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    let Some(input) = input else {
        return Ok(());
    };
    crate::disk::paths::ensure_private_runtime_dir(&dir).map_err(std::io::Error::other)?;
    crate::disk::atomic::write_temp_then_rename(
        &dir.join(WAIT_CONTEXT_FILE),
        &serde_json::json!({ "input": input }),
    )
    .map_err(std::io::Error::other)
}

const WAIT_CONTEXT_FILE: &str = "context.json";
const WAIT_VERDICT_FILE: &str = "verdict.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct RecordedWaitVerdict {
    armed_at: jiff::Timestamp,
    verdict: WatchVerdict,
}

/// Host path of wait `name`'s terminal verdict sidecar inside its context directory.
pub(super) fn wait_verdict_path(output: &Path) -> PathBuf {
    wait_context_dir(output).join(WAIT_VERDICT_FILE)
}

/// Remove a stale `verdict.json` for `output` without disturbing `context.json`.
pub(super) fn clear_wait_verdict(output: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(wait_verdict_path(output)) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Atomically publish a shell's arming-bound terminal `WatchVerdict` (`Exited` or `TimedOut`)
/// beside its output so the elder can recover it if the watcher's own `loop run` delivery fails.
pub(super) fn publish_wait_verdict(
    output: &Path,
    armed_at: jiff::Timestamp,
    verdict: &WatchVerdict,
) -> std::io::Result<()> {
    let dir = wait_context_dir(output);
    crate::disk::paths::ensure_private_runtime_dir(&dir).map_err(std::io::Error::other)?;
    crate::disk::atomic::write_temp_then_rename(
        &dir.join(WAIT_VERDICT_FILE),
        &RecordedWaitVerdict {
            armed_at,
            verdict: verdict.clone(),
        },
    )
    .map_err(std::io::Error::other)
}

/// Read the recorded terminal shell verdict (`Exited` or `TimedOut`) beside `output`, if present,
/// valid, and bound to `expected_armed_at`. Absent files and mismatched armings return `None`
/// silently; corrupt files or non-shell-terminal variants warn and return `None`.
pub(super) fn read_wait_verdict_at(
    output: &Path,
    expected_armed_at: jiff::Timestamp,
) -> Option<WatchVerdict> {
    let path = wait_verdict_path(output);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "reading wait verdict sidecar");
            return None;
        }
    };
    match serde_json::from_slice::<RecordedWaitVerdict>(&bytes) {
        Ok(recorded) if recorded.armed_at != expected_armed_at => None,
        Ok(RecordedWaitVerdict {
            verdict: verdict @ (WatchVerdict::Exited { .. } | WatchVerdict::TimedOut { .. }),
            ..
        }) => Some(verdict),
        Ok(RecordedWaitVerdict { verdict, .. }) => {
            tracing::warn!(
                path = %path.display(),
                ?verdict,
                "ignoring non-shell-terminal wait verdict sidecar"
            );
            None
        }
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "ignoring corrupt wait verdict sidecar"
            );
            None
        }
    }
}

/// Read the recorded terminal shell verdict (`Exited` or `TimedOut`) for wait `name`, if present,
/// valid, and bound to `entry`'s `wait_meta.armed_at`.
pub(super) fn read_wait_verdict(
    paths: &StatePaths,
    name: &str,
    entry: &TaskEntry,
) -> Option<WatchVerdict> {
    let armed_at = entry.wait_meta.as_ref()?.armed_at;
    read_wait_verdict_at(&wait_output_path(paths, name, entry), armed_at)
}

pub(super) fn read_wait_tail(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(WAIT_TAIL_CAP as u64);
    file.seek(std::io::SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(WAIT_TAIL_CAP);
    file.take(WAIT_TAIL_CAP as u64).read_to_end(&mut bytes)?;
    let output = String::from_utf8_lossy(&bytes);
    let mut start = output.len().saturating_sub(WAIT_TAIL_CAP);
    while !output.is_char_boundary(start) {
        start += 1;
    }
    Ok(output[start..].to_owned())
}

pub(crate) fn lifecycle_signal(event: &crate::agents::LifecycleEvent) -> Option<Signal> {
    if !matches!(
        event.signal,
        crate::agents::LifecycleSignal::Ended | crate::agents::LifecycleSignal::Lost
    ) && matches!(
        event.transition,
        crate::agents::LifecycleTransition::Ignored { .. }
    ) {
        return None;
    }
    let (name, errored) = match &event.signal {
        crate::agents::LifecycleSignal::Registered
        | crate::agents::LifecycleSignal::SubagentStarted => ("agent.started", false),
        crate::agents::LifecycleSignal::TurnEnded { errored, .. } if *errored => {
            ("agent.failed", true)
        }
        crate::agents::LifecycleSignal::TurnEnded { .. } => ("agent.idle", false),
        crate::agents::LifecycleSignal::AwaitingInput { .. } => ("agent.waiting", false),
        crate::agents::LifecycleSignal::Ended
        | crate::agents::LifecycleSignal::Lost
        | crate::agents::LifecycleSignal::SubagentStopped { .. } => ("agent.ended", false),
        _ => return None,
    };
    let mut payload = Map::from_iter([
        (
            "kind".to_owned(),
            Value::String(event.kind.as_str().to_owned()),
        ),
        (
            "session".to_owned(),
            Value::String(event.agent_id.as_str().to_owned()),
        ),
        (
            "status".to_owned(),
            Value::String(event.status.as_str().to_owned()),
        ),
        ("errored".to_owned(), Value::Bool(errored)),
    ]);
    if let Some(agent_name) = &event.agent_name {
        payload.insert("handle".to_owned(), Value::String(format!("@{agent_name}")));
    }
    if let Some(parent) = &event.parent_agent_id {
        payload.insert(
            "parent".to_owned(),
            Value::String(parent.as_str().to_owned()),
        );
    }
    // These literals are covered by the signal-name grammar test.
    let name = name.parse().expect("static lifecycle signal name is valid");
    Some(Signal {
        name,
        payload,
        source: SignalSource::Lifecycle,
        watch: None,
    })
}

pub fn run_watcher(store: &Store, workspace: &ResolvedWorkspace, name: &str) -> anyhow::Result<()> {
    let Some(_guard) =
        acquire_watch_lock(store.runtime_paths(), name).context("locking wait watcher")?
    else {
        return Ok(());
    };
    let catalog = TaskCatalog::load(Some(&workspace.project_root))?;
    let Some(task) = catalog.watcher_for(name) else {
        anyhow::bail!("no wait named {name} in the catalog");
    };
    if task.entry().resolved_root() != workspace.project_root {
        anyhow::bail!(
            "wait {name} belongs to {}, watcher started for {}",
            task.entry().resolved_root().display(),
            workspace.project_root.display()
        );
    }
    let Some(WatchSpec::Command(command)) = &task.entry().watch else {
        anyhow::bail!("wait {name} has no watch");
    };
    let deadline = match task.entry().expires {
        None => WatchDeadline::Watch,
        Some(expires) => WatchDeadline::WatchKillAfter(
            std::time::Duration::try_from(expires.duration_since(jiff::Timestamp::now()))
                .unwrap_or_default(),
        ),
    };
    let output_path = wait_output_path(store.paths(), name, task.entry());
    if let Err(err) = clear_wait_verdict(&output_path) {
        tracing::warn!(task = name, error = %err, "clearing stale wait verdict sidecar");
    }
    let context_dir = wait_context_dir(&output_path);
    let env = std::collections::BTreeMap::from_iter(
        context_dir.join(WAIT_CONTEXT_FILE).is_file().then(|| {
            (
                "RIMZ_WORKFLOW_DIR".to_owned(),
                context_dir.display().to_string(),
            )
        }),
    );
    let file = OpenOptions::new()
        .append(true)
        .open(&output_path)
        .with_context(|| format!("opening wait output {}", output_path.display()))?;
    let started = std::time::Instant::now();
    let outcome = run_command(
        &task.entry().run_dir(),
        command,
        deadline,
        CheckEcho::Tee { file },
        &env,
        &mut None,
    )?;
    // A stop ends the watcher along with its command, so its outcome goes unsent.
    if outcome.interrupted() {
        return Ok(());
    }
    let check = check_record(&outcome);
    let elapsed_ms = elapsed_millis(started);
    let verdict = if outcome.timed_out() {
        WatchVerdict::TimedOut { elapsed_ms }
    } else {
        WatchVerdict::Exited {
            code: check.code,
            elapsed_ms,
        }
    };
    if let Some(armed_at) = task.entry().wait_meta.as_ref().map(|meta| meta.armed_at)
        && let Err(err) = publish_wait_verdict(&output_path, armed_at, &verdict)
    {
        tracing::warn!(task = name, error = %err, "recording wait verdict sidecar");
    }
    let signal = Signal {
        name: format!("shell.{name}")
            .parse()
            .expect("generated shell signal name is valid"),
        payload: Map::new(),
        source: SignalSource::Watch,
        watch: Some(WatchOutcome::measured(verdict, check.output, &output_path)),
    };
    if let Err(err) = store.append_signal(&workspace.session_name, (&signal).into()) {
        tracing::warn!(task = name, error = %err, "appending wait signal");
    }
    if let Err(err) = fire_signal_with_wait(
        store.runtime_paths(),
        &workspace.project_root,
        &signal,
        true,
        SignalRetirement::Run,
    ) {
        tracing::warn!(task = name, error = %err, "firing watched wait");
    }
    Ok(())
}

fn elapsed_millis(started: std::time::Instant) -> u64 {
    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

/// The durable agent rows of `project_root`, or none when they cannot be read:
/// retirement acts on positive evidence of an end, never on a failed read.
///
/// The audit scope is load-bearing. A runtime-scoped snapshot expels every row
/// carrying `ended_at` (`store::runtime`'s visibility rule), which is precisely
/// the evidence the retirement predicate needs, so it would see an ended session
/// as merely absent and leave its rows standing.
fn audit_agents(project_root: &Path) -> crate::store::runtime::AuditRows {
    let read = || -> anyhow::Result<crate::store::runtime::AuditRows> {
        let paths = crate::disk::paths::StatePaths::for_project_root(project_root)?;
        Ok(crate::store::runtime::audit_rows(&paths)?)
    };
    read().unwrap_or_else(|err| {
        tracing::warn!(error = %err, "loop: failed to read agent state before firing");
        crate::store::runtime::AuditRows::default()
    })
}

/// Record and fire a best-effort signal after its originating operation succeeded.
pub fn emit_in_process(store: &Store, session_name: &str, project_root: &Path, signal: &Signal) {
    if let Err(error) = store.append_signal(session_name, signal.into()) {
        tracing::warn!(%error, name = %signal.name, "could not append signal");
        return;
    }
    if let Err(error) = fire_signal(store.runtime_paths(), project_root, signal) {
        tracing::warn!(%error, name = %signal.name, "could not fire signal tasks");
    }
}

/// Fire matching tasks in the emitter process. Signal events are never replayed.
pub fn fire_signal(
    runtime: &RuntimePaths,
    project_root: &Path,
    signal: &Signal,
) -> Result<SignalFire, serde_json::Error> {
    fire_signal_with_wait(runtime, project_root, signal, false, SignalRetirement::Run)
}

pub(in crate::harness) fn fire_signal_after_retirement(
    runtime: &RuntimePaths,
    project_root: &Path,
    signal: &Signal,
) -> Result<SignalFire, serde_json::Error> {
    fire_signal_with_wait(
        runtime,
        project_root,
        signal,
        false,
        SignalRetirement::AlreadyRan,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignalRetirement {
    Run,
    AlreadyRan,
}

#[derive(Debug, Default)]
pub struct SignalFire {
    pub started: Vec<String>,
    pub not_started: Vec<String>,
    /// Tasks subscribed to the signal's name or family whose match filter excluded its payload;
    /// a task on a sibling name is not listed.
    pub excluded: Vec<String>,
}

fn fire_signal_with_wait(
    runtime: &RuntimePaths,
    project_root: &Path,
    signal: &Signal,
    wait: bool,
    retirement: SignalRetirement,
) -> Result<SignalFire, serde_json::Error> {
    let fired_at = jiff::Timestamp::now();
    wake_workflows(project_root, signal.source);
    if retirement == SignalRetirement::Run
        && let Err(err) =
            super::arm::retire_ended_sessions(project_root, || audit_agents(project_root))
    {
        tracing::warn!(error = %err, "loop: failed to retire ended sessions before firing");
    }
    let catalog = TaskCatalog::load_lenient(Some(project_root));
    let mut tasks: Vec<(String, super::catalog::LoadedTask)> =
        super::fire::workspace_visible_tasks(&catalog, runtime)
            .into_iter()
            .collect();
    if signal.source == SignalSource::Watch
        && let Some(watch_name) = signal
            .name
            .as_str()
            .strip_prefix("shell.")
            .or_else(|| signal.name.as_str().strip_prefix("wait."))
        && let Some((_, task)) = catalog.shadowed_watch_tasks().find(|(name, task)| {
            *name == watch_name
                && WorkspaceId::from_project_root(&task.entry().resolved_root())
                    == runtime.workspace_id
        })
    {
        tasks.push((watch_name.to_owned(), task.clone()));
    }
    let mut fired = SignalFire::default();
    let arming_entries = match arming::load() {
        Ok(arming) => arming,
        Err(error) => {
            tracing::warn!(%error, "loop: the task record is unreadable; no task fires");
            return Ok(fired);
        }
    };
    for (name, task) in &tasks {
        let Ok(parsed) = task.trigger() else { continue };
        let resolution = parsed.trigger.resolve(name, signal);
        if resolution == SignalResolution::Ignore {
            continue;
        }
        if resolution == SignalResolution::Excluded {
            fired.excluded.push(name.clone());
            continue;
        }
        let key = task.key(name);
        if task.is_held()
            || arming::ArmState::resolve(
                arming_entries.get(&key),
                task.source(),
                jiff::Timestamp::now(),
            ) != arming::ArmState::Live
        {
            if resolution == SignalResolution::Deliver {
                fired.not_started.push(name.clone());
            }
            continue;
        }
        if resolution == SignalResolution::Skip {
            use super::run_log::{LoopRunMode, LoopRunRecord, LoopRunResult, SignalRecord};
            let mut record = LoopRunRecord::new(
                name,
                LoopRunResult::SignalSkipped,
                LoopRunMode::Scheduled,
                0,
            );
            record.signal = Some(SignalRecord {
                name: signal.name.clone(),
                payload: signal.payload.clone(),
            });
            super::run_log::record_transition(task, &record);
            continue;
        }
        let outcome = if wait && matches!(parsed.trigger, super::Trigger::Watch(_)) {
            super::fire::wait_loop_run(runtime, task, Some(project_root), name, signal, fired_at)
        } else {
            super::fire::spawn_loop_run(
                runtime,
                task,
                Some(project_root),
                name,
                Some((signal, fired_at)),
                None,
                None,
                super::fire::LoopRunHost::Detached,
            )
        };
        if outcome == super::fire::LaunchOutcome::Started {
            fired.started.push(name.clone());
        } else {
            fired.not_started.push(name.clone());
        }
    }
    Ok(fired)
}

fn source_wakes_workflows(source: SignalSource) -> bool {
    source != SignalSource::Lifecycle
}

/// Wake the pass of each script run that watches: a signal may have made its condition true.
fn wake_workflows(project_root: &Path, source: SignalSource) {
    if !source_wakes_workflows(source) {
        return;
    }
    let paths = match StatePaths::for_project_root(project_root) {
        Ok(paths) => paths,
        Err(error) => {
            tracing::warn!(%error, "could not wake workflows");
            return;
        }
    };
    match woken_runs(&paths, source) {
        Ok(runs) => {
            for id in runs {
                crate::harness::run::wake_workflow_run(&paths, &id);
            }
        }
        Err(error) => tracing::warn!(%error, "could not wake workflows"),
    }
}

/// The runs a signal from `source` wakes: each not ended with an open `watch` step. A lifecycle
/// signal wakes none, since an agent's lifecycle changes nothing a watch's condition reads; the
/// tick's recheck stays the backstop.
fn woken_runs(
    paths: &StatePaths,
    source: SignalSource,
) -> crate::store::workflow_run::Result<Vec<crate::ids::WorkflowRunId>> {
    use crate::store::workflow_run::Work;
    if !source_wakes_workflows(source) {
        return Ok(Vec::new());
    }
    Ok(crate::store::workflow_run::listing(paths)?
        .iter()
        .filter(|run| {
            run.ended.is_none()
                && run
                    .open
                    .values()
                    .any(|step| matches!(step.work, Work::Watch))
        })
        .map(|run| run.id.clone())
        .collect())
}

fn watch_lock_path(runtime: &RuntimePaths, name: &str) -> std::path::PathBuf {
    runtime.lock_path(format!("loop-watch-{name}.lock"))
}

pub(super) fn acquire_watch_lock(
    runtime: &RuntimePaths,
    name: &str,
) -> std::io::Result<Option<lease::Lease>> {
    let path = watch_lock_path(runtime, name);
    match lease::claim(&path, |file| {
        serde_json::to_writer(
            file,
            &RunLockInfo {
                pid: std::process::id(),
                started_at: jiff::Timestamp::now(),
            },
        )
        .map_err(std::io::Error::other)
    })? {
        lease::LeaseAttempt::Acquired(guard) => Ok(Some(guard)),
        lease::LeaseAttempt::Held(_) => Ok(None),
    }
}

pub fn watcher_info(runtime: &RuntimePaths, name: &str) -> std::io::Result<Option<RunLockInfo>> {
    let path = watch_lock_path(runtime, name);
    match lease::probe(&path)? {
        lease::LeaseState::Free => Ok(None),
        lease::LeaseState::Held(bytes) => Ok(serde_json::from_slice(&bytes).ok()),
    }
}

pub fn stop_watcher(runtime: &RuntimePaths, name: &str) -> std::io::Result<bool> {
    let Some(info) = watcher_info(runtime, name)? else {
        return Ok(false);
    };
    // `watcher_info` opens its own descriptor, so flock reports the lock held
    // even to the process holding it and hands back that holder's own pid. A
    // watcher that retires its own row mid-fire — the reconcile at the top of
    // `fire_signal_with_wait` reaches here through `arm::retire_session` — would
    // otherwise `killpg` its own group and take the fire, its delivery, and the
    // watched command with it.
    if info.pid == std::process::id() {
        return Ok(false);
    }
    let Ok(pid) = i32::try_from(info.pid) else {
        return Ok(false);
    };
    if pid <= 0 {
        return Ok(false);
    }
    let group = nix::unistd::Pid::from_raw(pid);
    match nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGTERM) {
        Ok(()) => {
            // Wake stopped group members so the pending SIGTERM is delivered.
            let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGCONT);
            Ok(true)
        }
        Err(nix::errno::Errno::ESRCH) => Ok(true),
        Err(err) => Err(std::io::Error::other(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{
        AgentStatus, LifecycleEvent, LifecycleSignal, LifecycleTransition, TurnPhase,
    };
    use crate::ids::{AgentKind, AgentSessionId, EventId, WorkspaceId};

    #[test]
    fn watcher_probes_never_defeat_a_starting_watcher() {
        let dir = tempfile::tempdir().unwrap();
        let runtime =
            RuntimePaths::under(WorkspaceId::from_project_root(dir.path()), dir.path()).unwrap();
        std::fs::create_dir_all(&runtime.locks_dir).unwrap();
        let path = watch_lock_path(&runtime, "race");
        drop(acquire_watch_lock(&runtime, "race").unwrap().unwrap());
        assert!(
            !path.exists(),
            "releasing a watch lock must remove its file"
        );
        std::fs::write(&path, b"").unwrap();
        let info = lease::assert_waits_for_gate(&path, || watcher_info(&runtime, "race")).unwrap();
        assert!(info.is_none());
        let claim =
            lease::assert_waits_for_gate(&path, || acquire_watch_lock(&runtime, "race")).unwrap();
        assert!(claim.is_some());
    }

    #[test]
    fn a_signal_but_a_lifecycle_one_wakes_the_runs_not_ended_that_watch() {
        let root = tempfile::tempdir().unwrap();
        let paths = StatePaths::for_project_root(root.path()).unwrap();
        let at = jiff::Timestamp::from_second(0).unwrap();
        let mut ids = Vec::new();
        for (work, ended) in [("watch", false), ("due", false), ("watch", true)] {
            let id = crate::ids::WorkflowRunId::new();
            let mut record = serde_json::json!({
                "version": crate::store::workflow_run::VERSION, "id": id,
                "origin": {"name": "review"}, "checkout": root.path(), "engine": 1,
                "bounds": {"launches": 50, "steps": 10000, "parallel": 8}, "launches": 0,
                "files": 1, "log": {"generation": 1, "length": 0, "lines": 0}, "journal": 0,
                "open": {"1": {"number": 1, "block": work, "object": {}, "digest": "d",
                    "summary": "s", "opened": at, "attempt": 1, "work": {"kind": work}}},
                "created_at": at
            });
            if ended {
                record["ended"] = serde_json::json!({"ending": {"state": "canceled"}, "at": at});
            }
            let run = paths.workflow_run(&id);
            std::fs::create_dir_all(&run.home).unwrap();
            std::fs::write(&run.record, serde_json::to_vec(&record).unwrap()).unwrap();
            ids.push(id);
        }
        let woken = |source| woken_runs(&paths, source).unwrap();
        assert_eq!(
            [woken(SignalSource::Lifecycle), woken(SignalSource::Cli)],
            [Vec::new(), vec![ids[0].clone()]]
        );

        let before = crate::disk::paths::workspace_dir_scan_count();
        wake_workflows(root.path(), SignalSource::Lifecycle);
        assert_eq!(
            crate::disk::paths::workspace_dir_scan_count() - before,
            0,
            "lifecycle signals must skip state-path resolution before scanning workspaces"
        );
        let before = crate::disk::paths::workspace_dir_scan_count();
        wake_workflows(root.path(), SignalSource::Cli);
        assert_eq!(
            crate::disk::paths::workspace_dir_scan_count() - before,
            1,
            "matching signal sources still resolve state paths to wake runs"
        );
    }

    #[test]
    fn wait_verdict_sidecar_roundtrips_shell_terminals_and_clears_without_touching_context() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            StatePaths::for_project_root_under(dir.path(), &dir.path().join("home")).unwrap();
        let armed_at = jiff::Timestamp::UNIX_EPOCH;
        let other_armed_at = armed_at + jiff::SignedDuration::from_secs(5);
        let entry = TaskEntry {
            wait_meta: Some(crate::config::WaitMeta {
                armed_at,
                delay: None,
                reader: Some("planner".to_owned()),
                joined_until: None,
            }),
            ..TaskEntry::default()
        };
        let output = wait_output_path(&paths, "shell-verdict", &entry);
        assert_eq!(read_wait_verdict(&paths, "shell-verdict", &entry), None);
        assert!(clear_wait_verdict(&output).is_ok());

        for verdict in [
            WatchVerdict::Exited {
                code: Some(0),
                elapsed_ms: 42,
            },
            WatchVerdict::Exited {
                code: Some(3),
                elapsed_ms: 1_250,
            },
            WatchVerdict::Exited {
                code: None,
                elapsed_ms: 500,
            },
            WatchVerdict::TimedOut { elapsed_ms: 9_000 },
        ] {
            publish_wait_verdict(&output, armed_at, &verdict).unwrap();
            assert_eq!(
                read_wait_verdict(&paths, "shell-verdict", &entry),
                Some(verdict)
            );
            assert_eq!(
                read_wait_verdict_at(&output, other_armed_at),
                None,
                "sidecar from an earlier arming must be ignored silently"
            );
        }

        let mut rearmed = entry.clone();
        rearmed.wait_meta.as_mut().unwrap().armed_at = other_armed_at;
        assert_eq!(read_wait_verdict(&paths, "shell-verdict", &rearmed), None);
        let mut no_meta = entry.clone();
        no_meta.wait_meta = None;
        assert_eq!(read_wait_verdict(&paths, "shell-verdict", &no_meta), None);

        let input = serde_json::json!({"step": 1}).as_object().unwrap().clone();
        publish_wait_context(&paths, "shell-verdict", &entry, Some(&input)).unwrap();
        assert!(
            !wait_verdict_path(&output).exists(),
            "arming a reused wait clears any prior verdict sidecar"
        );
        let context_path = wait_context_dir(&output).join(WAIT_CONTEXT_FILE);
        assert!(context_path.is_file());

        publish_wait_verdict(
            &output,
            armed_at,
            &WatchVerdict::Exited {
                code: Some(2),
                elapsed_ms: 99,
            },
        )
        .unwrap();
        clear_wait_verdict(&output).unwrap();
        assert!(!wait_verdict_path(&output).exists());
        assert!(
            context_path.is_file(),
            "clear_wait_verdict must keep context.json intact"
        );

        for rejected in [
            WatchVerdict::Running { elapsed_ms: 1_000 },
            WatchVerdict::Lost {
                detail: "gone".to_owned(),
                elapsed_ms: 1_000,
            },
            WatchVerdict::Met {
                elapsed_ms: 1_000,
                line: None,
            },
            WatchVerdict::NotMet { elapsed_ms: 1_000 },
        ] {
            publish_wait_verdict(&output, armed_at, &rejected).unwrap();
            assert_eq!(
                read_wait_verdict_at(&output, armed_at),
                None,
                "non-shell-terminal variant must be ignored: {rejected:?}"
            );
        }

        // Bare unversioned WatchVerdict JSON without armed_at and corrupt JSON both return None.
        let bare = serde_json::to_vec(&WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 10,
        })
        .unwrap();
        std::fs::write(wait_verdict_path(&output), bare).unwrap();
        assert_eq!(read_wait_verdict_at(&output, armed_at), None);

        std::fs::write(wait_verdict_path(&output), b"{not json").unwrap();
        assert_eq!(read_wait_verdict_at(&output, armed_at), None);

        publish_wait_context(&paths, "shell-verdict", &entry, None).unwrap();
        assert!(!wait_context_dir(&output).exists());
    }

    #[test]
    fn wait_tail_bounds_lossy_utf8_and_keeps_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wait.log");
        let mut bytes = vec![0xff; WAIT_TAIL_CAP * 2];
        bytes.extend_from_slice(b"final diagnostic");
        std::fs::write(&path, bytes).unwrap();
        let tail = read_wait_tail(&path).unwrap();
        assert!(tail.len() <= WAIT_TAIL_CAP);
        assert!(tail.ends_with("final diagnostic"));
        assert!(tail.contains('�'));
        std::fs::write(&path, "short output").unwrap();
        assert_eq!(read_wait_tail(&path).unwrap(), "short output");
    }

    fn lifecycle_event(signal: LifecycleSignal) -> LifecycleEvent {
        LifecycleEvent {
            v: 1,
            event_id: EventId::parse("evt_018f47a2c00070008000000000000000").unwrap(),
            at: "2026-06-01T12:00:00Z".parse().unwrap(),
            workspace_id: WorkspaceId::parse("ws_0123456789abcdef01234567").unwrap(),
            kind: AgentKind::new_unchecked("claude"),
            agent_id: AgentSessionId::from("session-1"),
            agent_name: Some("coder".to_owned()),
            parent_agent_id: Some(AgentSessionId::from("session-parent")),
            signal,
            prior_status: Some(AgentStatus::Running),
            status: AgentStatus::Success,
            phase: TurnPhase::Idle,
            transition: LifecycleTransition::Normal,
            compaction_closed: false,
            waiting_cleared: false,
        }
    }

    #[test]
    fn lifecycle_events_derive_the_public_signal_table() {
        for (input, expected, errored) in [
            (LifecycleSignal::Registered, "agent.started", false),
            (LifecycleSignal::SubagentStarted, "agent.started", false),
            (
                LifecycleSignal::TurnEnded {
                    errored: false,
                    parked_on_background: false,
                    turn_id: None,
                },
                "agent.idle",
                false,
            ),
            (
                LifecycleSignal::TurnEnded {
                    errored: true,
                    parked_on_background: false,
                    turn_id: None,
                },
                "agent.failed",
                true,
            ),
            (
                LifecycleSignal::AwaitingInput {
                    extra_questions: 0,
                    kind: crate::agents::AskKind::Question,
                    ask_id: None,
                    detail: None,
                    native_key: None,
                    granted_mode: None,
                    permission_tool: None,
                    plan_excerpt: None,
                },
                "agent.waiting",
                false,
            ),
            (LifecycleSignal::Ended, "agent.ended", false),
            (LifecycleSignal::Lost, "agent.ended", false),
            (
                LifecycleSignal::SubagentStopped { errored: true },
                "agent.ended",
                false,
            ),
        ] {
            let signal = lifecycle_signal(&lifecycle_event(input)).expect("derived signal");
            assert_eq!(signal.name.as_str(), expected);
            assert_eq!(signal.source, SignalSource::Lifecycle);
            assert_eq!(signal.payload["handle"], "@coder");
            assert_eq!(signal.payload["session"], "session-1");
            assert_eq!(signal.payload["parent"], "session-parent");
            assert_eq!(signal.payload["errored"], errored);
        }

        let mut ignored = lifecycle_event(LifecycleSignal::Registered);
        ignored.transition = LifecycleTransition::Ignored {
            reason: "duplicate".to_owned(),
        };
        assert_eq!(lifecycle_signal(&ignored), None);
        for terminal in [LifecycleSignal::Ended, LifecycleSignal::Lost] {
            ignored.signal = terminal;
            assert_eq!(
                lifecycle_signal(&ignored).unwrap().name.as_str(),
                "agent.ended"
            );
        }
        assert_eq!(
            lifecycle_signal(&lifecycle_event(LifecycleSignal::TurnStarted {
                turn_id: None
            })),
            None
        );
    }
}
