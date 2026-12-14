use super::super::catalog::TaskSource;
use super::super::task_record::{FireMark, TaskRecord, TaskRecords};
use super::super::tests::{seconds_before, zdt};
use super::*;

use crate::config::TaskEntry;
use crate::harness::schedule::task_record::ScopeKind;
use crate::ids::{FireId, TaskId};

const NAME: &str = "task";

#[test]
fn workflow_ticks_pace_rechecked_work_wake_on_passed_instants_and_retire_ended_runs() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let id: crate::ids::WorkflowRunId = "wf_0190b8172c0070008000000000000001".parse().unwrap();
    let paths = state.workflow_run(&id);
    std::fs::create_dir_all(&paths.home).unwrap();
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let watch = serde_json::json!({"kind": "watch"});
    let held = serde_json::json!({"kind": "held", "since": at(0), "hold": {"by": "room", "reason": "capacity"}});
    let launch = serde_json::json!({"kind": "launch", "launches": ["l1"]});
    let sleep = serde_json::json!({"kind": "sleep", "until": at(1230)});
    let empty = serde_json::Value::Null;
    let mut actual = Vec::new();
    let mut expected_stamps = Vec::new();
    for (now, work, expires, ended, report, expected) in [
        // A watch is rechecked once a tick.
        (1000, &watch, None, false, false, Some(1000)),
        (1059, &watch, None, false, false, Some(1000)),
        (1060, &watch, None, false, false, Some(1060)),
        // So is a step the room holds.
        (1100, &held, None, false, false, Some(1060)),
        (1120, &held, None, false, false, Some(1120)),
        // So is a launch, whose settlement's wake may be lost, and between ticks it is due once
        // its step's expiry passed.
        (1150, &launch, None, false, false, Some(1120)),
        (1180, &launch, None, false, false, Some(1180)),
        (1200, &launch, Some(1190), false, false, Some(1200)),
        // A sleeping step wakes between ticks once `until` passes.
        (1220, &sleep, None, false, false, Some(1200)),
        (1230, &sleep, None, false, false, Some(1230)),
        // So is an unended run with no open step.
        (1290, &empty, None, false, false, Some(1290)),
        // An ended run is due once a tick while it owes its report, and retired after.
        (1320, &launch, None, true, true, Some(1290)),
        (1350, &launch, None, true, true, Some(1350)),
        (1430, &launch, None, true, false, None),
    ] {
        let mut record = serde_json::json!({
            "version": crate::store::workflow_run::VERSION, "id": id, "origin": {"name": "review"},
            "checkout": root.path(), "engine": 1,
            "bounds": {"launches": 50, "steps": 10000, "parallel": 8}, "launches": 0, "files": 1,
            "log": {"generation": 1, "length": 0, "lines": 0}, "journal": 0,
            "open": {"1": {"number": 1, "block": "agent", "object": {}, "digest": "d",
                "summary": "review", "opened": at(0), "attempt": 1,
                "expires": expires.map(at), "work": work}},
            "created_at": at(0), "report": report
        });
        if ended || work.is_null() {
            record["open"] = serde_json::json!({});
        }
        if ended {
            record["ended"] = serde_json::json!({"ending": {"state": "canceled"}, "at": at(1400)});
        }
        std::fs::write(&paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
        tick_workflows(&runtime, root.path(), at(now), LoopRunHost::Detached);
        let stamps = read_workflow_tick_stamps(&cache);
        actual.push((now, stamps.get(&id).copied()));
        expected_stamps.push((now, expected.map(at)));
    }
    assert_eq!(actual, expected_stamps);
}

#[test]
fn workflow_ticks_skip_paused_instants_and_wake_when_a_moved_instant_passes() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let id: crate::ids::WorkflowRunId = "wf_0190b8172c0070008000000000000002".parse().unwrap();
    let paths = state.workflow_run(&id);
    std::fs::create_dir_all(&paths.home).unwrap();
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let mut actual = Vec::new();
    let mut expected_stamps = Vec::new();
    for (now, step_expires, step_paused, run_expires, run_paused, expected) in [
        // Seed initial tick stamp at 1000.
        (1000, Some(1020), Some(1005), Some(1025), Some(1005), 1000),
        // Between 60s ticks, a marked step expiry (1020) and run expiry (1025) do not wake.
        (1030, Some(1020), Some(1005), Some(1025), Some(1005), 1000),
        // After unpause, instants moved to 1045 / 1050: still quiet at 1040.
        (1040, Some(1045), None, Some(1050), None, 1000),
        // Wakes once the moved step instant (1045) passes.
        (1045, Some(1045), None, Some(1050), None, 1045),
        // Wakes again once the moved run instant (1050) passes.
        (1050, None, None, Some(1050), None, 1050),
    ] {
        let mark =
            |since: Option<i64>| since.map(|s| serde_json::json!({"since": at(s), "step": 1}));
        let mut bounds = serde_json::json!({
            "launches": 50,
            "steps": 10000,
            "parallel": 8,
            "expires": run_expires.map(at),
        });
        if let Some(paused) = mark(run_paused) {
            bounds["paused"] = paused;
        }
        let mut step = serde_json::json!({
            "number": 1,
            "block": "agent",
            "object": {},
            "digest": "d",
            "summary": "review",
            "opened": at(0),
            "attempt": 1,
            "expires": step_expires.map(at),
            "work": {"kind": "launch", "launches": ["l1"]},
        });
        if let Some(paused) = mark(step_paused) {
            step["paused"] = paused;
        }
        let record = serde_json::json!({
            "version": crate::store::workflow_run::VERSION,
            "id": id,
            "origin": {"name": "review"},
            "checkout": root.path(),
            "engine": 1,
            "bounds": bounds,
            "launches": 0,
            "files": 1,
            "log": {"generation": 1, "length": 0, "lines": 0},
            "journal": 0,
            "open": {"1": step},
            "created_at": at(0),
            "report": false,
        });
        std::fs::write(&paths.record, serde_json::to_vec(&record).unwrap()).unwrap();
        tick_workflows(&runtime, root.path(), at(now), LoopRunHost::Detached);
        let stamps = read_workflow_tick_stamps(&cache);
        actual.push((now, stamps.get(&id).copied()));
        expected_stamps.push((now, Some(at(expected))));
    }
    assert_eq!(actual, expected_stamps);
}

fn read_workflow_tick_stamps(cache: &Path) -> BTreeMap<crate::ids::WorkflowRunId, Timestamp> {
    let raw: BTreeMap<crate::ids::WorkflowRunId, serde_json::Value> =
        crate::disk::atomic::read_json_cache(cache);
    raw.into_iter()
        .filter_map(|(id, value)| {
            let at = value
                .as_str()
                .or_else(|| value.get("at").and_then(serde_json::Value::as_str))?;
            Some((id, at.parse::<Timestamp>().ok()?))
        })
        .collect()
}

fn seed_workflow_record(
    state: &StatePaths,
    id: &crate::ids::WorkflowRunId,
    checkout: &Path,
    block: &str,
    work: serde_json::Value,
) {
    seed_workflow_record_raw(
        state,
        id,
        checkout,
        Some((block, work)),
        false,
        false,
        serde_json::json!([]),
    );
}

fn seed_ended_workflow_record(
    state: &StatePaths,
    id: &crate::ids::WorkflowRunId,
    checkout: &Path,
    report: bool,
    owed: serde_json::Value,
) {
    seed_workflow_record_raw(state, id, checkout, None, true, report, owed);
}

fn seed_workflow_record_raw(
    state: &StatePaths,
    id: &crate::ids::WorkflowRunId,
    checkout: &Path,
    open_step: Option<(&str, serde_json::Value)>,
    ended: bool,
    report: bool,
    owed: serde_json::Value,
) {
    let paths = state.workflow_run(id);
    std::fs::create_dir_all(&paths.home).unwrap();
    let zero = Timestamp::from_second(0).unwrap();
    let open = match open_step {
        Some((block, work)) if !ended => serde_json::json!({
            "1": {
                "number": 1,
                "block": block,
                "object": {},
                "digest": "d",
                "summary": "step",
                "opened": zero,
                "attempt": 1,
                "work": work,
            }
        }),
        _ => serde_json::json!({}),
    };
    let mut record = serde_json::json!({
        "version": crate::store::workflow_run::VERSION,
        "id": id,
        "origin": {"name": "review"},
        "checkout": checkout,
        "engine": 1,
        "bounds": {"launches": 50, "steps": 10000, "parallel": 8},
        "launches": 1,
        "files": 1,
        "log": {"generation": 1, "length": 0, "lines": 0},
        "covered": 0,
        "journal": 0,
        "open": open,
        "owed": owed,
        "created_at": zero,
        "report": report,
    });
    if ended {
        record["ended"] = serde_json::json!({"ending": {"state": "canceled"}, "at": zero});
    }
    crate::disk::atomic::write_temp_then_rename(&paths.record, &record).unwrap();
}

fn seed_pinned_run(
    state: &StatePaths,
    workflow_id: &crate::ids::WorkflowRunId,
    worktree: &Path,
    status: crate::store::run::RunStatus,
) -> crate::store::run::RunRecord {
    seed_pinned_run_at_step(state, workflow_id, 1, worktree, status)
}

fn seed_pinned_run_at_step(
    state: &StatePaths,
    workflow_id: &crate::ids::WorkflowRunId,
    step: u64,
    worktree: &Path,
    status: crate::store::run::RunStatus,
) -> crate::store::run::RunRecord {
    std::fs::create_dir_all(&state.runs_dir).unwrap();
    let mut run = crate::store::run::RunRecord::new(
        state.workspace_id.clone(),
        crate::ids::AgentKind::new_unchecked("claude"),
        crate::agents::PermissionMode::Auto,
        "task".to_owned(),
        worktree.to_path_buf(),
    );
    run.status = status;
    run.workflow_step = Some(crate::store::workflow_run::Pin {
        run: workflow_id.clone(),
        step,
        attempt: 1,
    });
    crate::store::run::write(&state.runs_dir, &run).unwrap();
    run
}

struct LiveChild(Option<std::process::Child>);

impl LiveChild {
    fn spawn() -> Self {
        let child = std::process::Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self(Some(child))
    }

    fn process(&self) -> serde_json::Value {
        let pid = self.0.as_ref().unwrap().id();
        let start = crate::proc::process_start_token(pid);
        serde_json::json!({"pid": pid, "start": start})
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for LiveChild {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

#[test]
fn workflow_ticks_skip_idle_launch_until_backstop_and_wake_on_terminal_pin() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let id = crate::ids::WorkflowRunId::new();
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let mut pinned = seed_pinned_run(
        &state,
        &id,
        root.path(),
        crate::store::run::RunStatus::Pending,
    );
    seed_workflow_record(
        &state,
        &id,
        root.path(),
        "agent",
        serde_json::json!({"kind": "launch", "launches": [pinned.run_id.to_string()]}),
    );

    tick_workflows(&runtime, root.path(), at(1000), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1000)));

    pinned.status = crate::store::run::RunStatus::Running;
    crate::store::run::write(&state.runs_dir, &pinned).unwrap();
    tick_workflows(&runtime, root.path(), at(1060), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1000)));

    tick_workflows(&runtime, root.path(), at(1299), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1000)));

    tick_workflows(&runtime, root.path(), at(1300), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1300)));

    tick_workflows(&runtime, root.path(), at(1360), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1300)));

    pinned.status = crate::store::run::RunStatus::Completed;
    crate::store::run::write(&state.runs_dir, &pinned).unwrap();
    tick_workflows(&runtime, root.path(), at(1361), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1361)));

    tick_workflows(&runtime, root.path(), at(1421), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1361)));

    seed_workflow_record(
        &state,
        &id,
        root.path(),
        "agent",
        serde_json::json!({"kind": "launch", "launches": [pinned.run_id.to_string()], "handle": "@worker"}),
    );
    tick_workflows(&runtime, root.path(), at(1422), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1422)));
}

#[test]
fn workflow_ticks_wake_team_launch_on_board_stage_change() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let id = crate::ids::WorkflowRunId::new();
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let worktree = root.path().join("team-wt");
    let board = crate::harness::scratch::board_path(&worktree);
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(&board, "Stage: Implement (@leader)\n").unwrap();
    let leader = seed_pinned_run(
        &state,
        &id,
        &worktree,
        crate::store::run::RunStatus::Running,
    );
    seed_workflow_record(
        &state,
        &id,
        root.path(),
        "team",
        serde_json::json!({"kind": "launch", "launches": [leader.run_id.to_string()]}),
    );

    tick_workflows(&runtime, root.path(), at(1000), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1000)));

    tick_workflows(&runtime, root.path(), at(1060), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1000)));

    std::fs::write(&board, "Stage: Done\n").unwrap();
    tick_workflows(&runtime, root.path(), at(1061), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1061)));

    tick_workflows(&runtime, root.path(), at(1121), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1061)));

    tick_workflows(&runtime, root.path(), at(1361), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1361)));
}

#[test]
fn workflow_ticks_wake_command_and_starting_steps_when_process_dies() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let command_id = crate::ids::WorkflowRunId::new();
    let starting_id = crate::ids::WorkflowRunId::new();
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let mut command_host = LiveChild::spawn();
    let mut starter_proc = LiveChild::spawn();

    seed_workflow_record(
        &state,
        &command_id,
        root.path(),
        "shell",
        serde_json::json!({
            "kind": "command",
            "host": command_host.process(),
            "dir": root.path(),
            "files": root.path(),
        }),
    );
    seed_workflow_record(
        &state,
        &starting_id,
        root.path(),
        "agent",
        serde_json::json!({
            "kind": "starting",
            "starter": starter_proc.process(),
        }),
    );

    tick_workflows(&runtime, root.path(), at(1000), LoopRunHost::Detached);
    let stamps = read_workflow_tick_stamps(&cache);
    assert_eq!(stamps.get(&command_id), Some(&at(1000)));
    assert_eq!(stamps.get(&starting_id), Some(&at(1000)));

    tick_workflows(&runtime, root.path(), at(1060), LoopRunHost::Detached);
    let stamps = read_workflow_tick_stamps(&cache);
    assert_eq!(stamps.get(&command_id), Some(&at(1000)));
    assert_eq!(stamps.get(&starting_id), Some(&at(1000)));

    command_host.kill_and_wait();
    tick_workflows(&runtime, root.path(), at(1061), LoopRunHost::Detached);
    let stamps = read_workflow_tick_stamps(&cache);
    assert_eq!(stamps.get(&command_id), Some(&at(1061)));
    assert_eq!(stamps.get(&starting_id), Some(&at(1000)));

    starter_proc.kill_and_wait();
    tick_workflows(&runtime, root.path(), at(1062), LoopRunHost::Detached);
    let stamps = read_workflow_tick_stamps(&cache);
    assert_eq!(stamps.get(&command_id), Some(&at(1061)));
    assert_eq!(stamps.get(&starting_id), Some(&at(1062)));
}

#[test]
fn workflow_ticks_keep_minute_pace_for_held_watch_due_and_owed_runs() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let held_id = crate::ids::WorkflowRunId::new();
    let watch_id = crate::ids::WorkflowRunId::new();
    let due_id = crate::ids::WorkflowRunId::new();
    let report_id = crate::ids::WorkflowRunId::new();
    let owed_id = crate::ids::WorkflowRunId::new();

    seed_workflow_record(
        &state,
        &held_id,
        root.path(),
        "agent",
        serde_json::json!({
            "kind": "held",
            "since": at(0),
            "hold": {"by": "room", "reason": "capacity"},
        }),
    );
    seed_workflow_record(
        &state,
        &watch_id,
        root.path(),
        "watch",
        serde_json::json!({"kind": "watch"}),
    );
    seed_workflow_record(
        &state,
        &due_id,
        root.path(),
        "agent",
        serde_json::json!({"kind": "due"}),
    );
    seed_ended_workflow_record(&state, &report_id, root.path(), true, serde_json::json!([]));
    seed_ended_workflow_record(
        &state,
        &owed_id,
        root.path(),
        false,
        serde_json::json!([{"kind": "launches", "launches": ["l1"]}]),
    );
    let ids = [&held_id, &watch_id, &due_id, &report_id, &owed_id];

    for (now, expected) in [(1000, 1000), (1059, 1000), (1060, 1060), (1120, 1120)] {
        tick_workflows(&runtime, root.path(), at(now), LoopRunHost::Detached);
        let stamps = read_workflow_tick_stamps(&cache);
        for id in ids {
            assert_eq!(stamps.get(id), Some(&at(expected)), "run {id} at {now}");
        }
    }
}

#[test]
fn workflow_ticks_honor_legacy_timestamp_cache_entries() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let id = crate::ids::WorkflowRunId::new();
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let pinned = seed_pinned_run(
        &state,
        &id,
        root.path(),
        crate::store::run::RunStatus::Running,
    );
    seed_workflow_record(
        &state,
        &id,
        root.path(),
        "agent",
        serde_json::json!({"kind": "launch", "launches": [pinned.run_id.to_string()]}),
    );
    let mut legacy = BTreeMap::new();
    legacy.insert(id.clone(), at(1000));
    write_temp_then_rename_cache(&cache, &legacy).unwrap();
    let before_bytes = std::fs::read(&cache).unwrap();

    tick_workflows(&runtime, root.path(), at(1059), LoopRunHost::Detached);
    assert_eq!(std::fs::read(&cache).unwrap(), before_bytes);

    tick_workflows(&runtime, root.path(), at(1060), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1060)));

    tick_workflows(&runtime, root.path(), at(1120), LoopRunHost::Detached);
    assert_eq!(read_workflow_tick_stamps(&cache).get(&id), Some(&at(1060)));
}

#[test]
fn workflow_ticks_hourly_advances_for_idle_launch_runs() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let run_count = 13usize;
    let mut ids = Vec::with_capacity(run_count);
    for _ in 0..run_count {
        let id = crate::ids::WorkflowRunId::new();
        let pinned = seed_pinned_run(
            &state,
            &id,
            root.path(),
            crate::store::run::RunStatus::Running,
        );
        seed_workflow_record(
            &state,
            &id,
            root.path(),
            "agent",
            serde_json::json!({"kind": "launch", "launches": [pinned.run_id.to_string()]}),
        );
        ids.push(id);
    }

    let mut total_advances = 0usize;
    for minute in 0..60i64 {
        let now = at(1000 + minute * WORKFLOW_TICK_SECS);
        let due = collect_due_workflows(&runtime, root.path(), now);
        let stamps = read_workflow_tick_stamps(&cache);
        let stamped = ids
            .iter()
            .filter(|id| stamps.get(*id) == Some(&now))
            .count();
        assert_eq!(due.len(), stamped);
        total_advances += due.len();
    }
    assert_eq!(total_advances, run_count * 12);
}

#[test]
fn workflow_ticks_keep_minute_pace_for_timer_covered_team_launches() {
    let root = tempfile::tempdir().unwrap();
    let state = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&state).unwrap();
    let cache = runtime.lane_path("workflow-tick.json");
    let at = |second: i64| Timestamp::from_second(second).unwrap();
    let zero = at(0);
    let write_record =
        |id: &crate::ids::WorkflowRunId, bounds: serde_json::Value, open: serde_json::Value| {
            let paths = state.workflow_run(id);
            std::fs::create_dir_all(&paths.home).unwrap();
            let record = serde_json::json!({
                "version": crate::store::workflow_run::VERSION,
                "id": id,
                "origin": {"name": "review"},
                "checkout": root.path(),
                "engine": 1,
                "bounds": bounds,
                "launches": 1,
                "files": 1,
                "log": {"generation": 1, "length": 0, "lines": 0},
                "covered": 0,
                "journal": 0,
                "open": open,
                "owed": [],
                "created_at": zero,
                "report": false,
            });
            crate::disk::atomic::write_temp_then_rename(&paths.record, &record).unwrap();
        };
    let plain_bounds = |expires: Option<i64>| {
        let mut bounds = serde_json::json!({"launches": 50, "steps": 10000, "parallel": 8});
        if let Some(secs) = expires {
            bounds["expires"] = serde_json::json!(at(secs));
        }
        bounds
    };
    let launch_step = |number: u64,
                       parent: Option<u64>,
                       block: &str,
                       run_id: &crate::ids::RunId,
                       expires: Option<i64>,
                       paused: Option<i64>| {
        let mut step = serde_json::json!({
            "number": number,
            "block": block,
            "object": {},
            "digest": "d",
            "summary": "step",
            "opened": zero,
            "attempt": 1,
            "work": {"kind": "launch", "launches": [run_id.to_string()]},
        });
        if let Some(parent) = parent {
            step["parent"] = serde_json::json!(parent);
        }
        if let Some(secs) = expires {
            step["expires"] = serde_json::json!(at(secs));
        }
        if let Some(since) = paused {
            step["paused"] = serde_json::json!({"since": at(since), "step": number});
        }
        step
    };
    let workflow_step = |number: u64, expires: Option<i64>| {
        let mut step = serde_json::json!({
            "number": number,
            "block": "workflow",
            "object": {},
            "digest": "w",
            "summary": "nested",
            "opened": zero,
            "attempt": 1,
            "work": {"kind": "workflow"},
        });
        if let Some(secs) = expires {
            step["expires"] = serde_json::json!(at(secs));
        }
        step
    };

    let team_step_timer = crate::ids::WorkflowRunId::new();
    let pin = seed_pinned_run(
        &state,
        &team_step_timer,
        root.path(),
        crate::store::run::RunStatus::Running,
    );
    write_record(
        &team_step_timer,
        plain_bounds(None),
        serde_json::json!({"1": launch_step(1, None, "team", &pin.run_id, Some(2000), None)}),
    );

    let team_paused_timer = crate::ids::WorkflowRunId::new();
    let pin = seed_pinned_run(
        &state,
        &team_paused_timer,
        root.path(),
        crate::store::run::RunStatus::Running,
    );
    write_record(
        &team_paused_timer,
        plain_bounds(None),
        serde_json::json!({"1": launch_step(1, None, "team", &pin.run_id, Some(2000), Some(1005))}),
    );

    let team_enclosing_timer = crate::ids::WorkflowRunId::new();
    let pin = seed_pinned_run_at_step(
        &state,
        &team_enclosing_timer,
        2,
        root.path(),
        crate::store::run::RunStatus::Running,
    );
    write_record(
        &team_enclosing_timer,
        plain_bounds(None),
        serde_json::json!({
            "1": workflow_step(1, Some(2000)),
            "2": launch_step(2, Some(1), "team", &pin.run_id, None, None),
        }),
    );

    let team_run_timer = crate::ids::WorkflowRunId::new();
    let pin = seed_pinned_run(
        &state,
        &team_run_timer,
        root.path(),
        crate::store::run::RunStatus::Running,
    );
    write_record(
        &team_run_timer,
        plain_bounds(Some(2000)),
        serde_json::json!({"1": launch_step(1, None, "team", &pin.run_id, None, None)}),
    );

    let agent_timed = crate::ids::WorkflowRunId::new();
    let pin = seed_pinned_run(
        &state,
        &agent_timed,
        root.path(),
        crate::store::run::RunStatus::Running,
    );
    write_record(
        &agent_timed,
        plain_bounds(Some(2000)),
        serde_json::json!({"1": launch_step(1, None, "agent", &pin.run_id, Some(2000), None)}),
    );

    let team_sibling_timer = crate::ids::WorkflowRunId::new();
    let pin = seed_pinned_run_at_step(
        &state,
        &team_sibling_timer,
        2,
        root.path(),
        crate::store::run::RunStatus::Running,
    );
    write_record(
        &team_sibling_timer,
        plain_bounds(None),
        serde_json::json!({
            "1": workflow_step(1, Some(2000)),
            "2": launch_step(2, None, "team", &pin.run_id, None, None),
        }),
    );

    let minute_ids = [
        &team_step_timer,
        &team_paused_timer,
        &team_enclosing_timer,
        &team_run_timer,
    ];
    let backstop_ids = [&agent_timed, &team_sibling_timer];

    for (now, minute_expected, backstop_expected) in [
        (1000, 1000, 1000),
        (1059, 1000, 1000),
        (1060, 1060, 1000),
        (1120, 1120, 1000),
        (1299, 1299, 1000),
        (1300, 1299, 1300),
    ] {
        tick_workflows(&runtime, root.path(), at(now), LoopRunHost::Detached);
        let stamps = read_workflow_tick_stamps(&cache);
        for id in minute_ids {
            assert_eq!(
                stamps.get(id),
                Some(&at(minute_expected)),
                "timed team {id} at {now}"
            );
        }
        for id in backstop_ids {
            assert_eq!(
                stamps.get(id),
                Some(&at(backstop_expected)),
                "backstop run {id} at {now}"
            );
        }
    }
}

fn worktree_tasks(
    hold: Option<&str>,
) -> (
    tempfile::TempDir,
    BTreeMap<String, LoadedTask>,
    Vec<PathBuf>,
) {
    let root = tempfile::tempdir().unwrap();
    let owned: Vec<_> = ["a", "b"]
        .into_iter()
        .map(|name| root.path().join(name))
        .collect();
    for path in &owned {
        std::fs::create_dir(path).unwrap();
    }
    let tasks = one(loaded(TaskEntry {
        root: root.path().to_owned(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        once_per_checkout: Some(true),
        each_worktree: true,
        when: Some(vec!["team.stage=Done".into()]),
        hold: hold.map(str::to_owned),
        ..Default::default()
    }));
    (root, tasks, owned)
}

#[test]
fn worktree_scopes_normalize_marker_components() {
    let (root, tasks, _) = worktree_tasks(None);
    let owned = vec![root.path().join("b/../a")];
    let scoped = scoped_tasks(&tasks, &Default::default(), &owned).active;
    let scope = scoped.values().next().unwrap();
    assert_eq!(
        scope.checkout.as_deref(),
        Some(root.path().join("a").as_path())
    );
}

/// The record set holding `checkout` for `task`'s live record (bound as `NAME`) with one open
/// fire mark of `scope`.
fn holding(task: &LoadedTask, checkout: &Path, scope: ScopeKind) -> TaskRecords {
    let id = TaskId::new();
    let mut record = TaskRecord::new(task.binding(NAME));
    record.marks.insert(
        checkout.to_owned(),
        FireMark {
            fire: FireId::new(&id),
            at: Timestamp::now(),
            booked_by: Vec::new(),
            on: None,
            report: None,
            once: true,
            run: None,
            scope,
            result: None,
            kind: None,
            target: None,
            manual: false,
            opener: Some(super::super::task_record::ProcessMark::current()),
            child: None,
        },
    );
    let mut records = TaskRecords::empty();
    records.tasks.insert(id, record);
    records
}

#[test]
fn an_open_fire_holds_a_checkout_only_for_a_remembering_task() {
    let (_root, tasks, owned) = worktree_tasks(None);
    let records = holding(&tasks[NAME], &owned[0], ScopeKind::Worktree);
    let mut entry = tasks[NAME].entry().clone();
    let stay = scoped_tasks(&one(loaded(entry.clone())), &records, &owned)
        .active
        .len();
    entry.once_per_checkout = None;
    entry.when = None;
    entry.cron = Some("0 * * * *".into());
    let scheduled = scoped_tasks(&one(loaded(entry)), &records, &owned)
        .active
        .len();
    assert_eq!((stay, scheduled), (1, 2));
}

#[test]
fn condition_workflow_scopes_use_only_fire_marks_and_project_marks_cover_all() {
    let (root, tasks, owned) = worktree_tasks(None);
    let mut results = Vec::new();
    for (remember, condition, each_worktree, project) in [
        (true, true, true, false),
        (true, true, false, false),
        (true, true, true, true),
        (false, false, true, false),
        (true, false, true, false),
    ] {
        let entry = TaskEntry {
            once_per_checkout: remember.then_some(true),
            when: condition.then(|| vec!["team.stage=Done".into()]),
            cron: (!condition).then(|| "0 * * * *".into()),
            each_worktree,
            ..tasks[NAME].entry().clone()
        };
        let key = if project || !each_worktree {
            root.path().to_owned()
        } else {
            owned[0].clone()
        };
        let scope = if project {
            ScopeKind::Project
        } else {
            ScopeKind::Worktree
        };
        let records = holding(&tasks[NAME], &key, scope);
        results.push(
            scoped_tasks(&one(loaded(entry)), &records, &owned)
                .active
                .len(),
        );
    }
    // Only a `once-per-checkout` row reads its fire marks, whatever its trigger.
    assert_eq!(results, vec![1, 0, 0, 2, 1]);
}

/// An unreadable task record holds every task, remembering or not: the record carries every
/// task's arming and strikes, so no fire is read against an empty one.
#[test]
fn an_unreadable_task_record_holds_every_task() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::an_unreadable_task_record_holds_every_task",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let mut tasks: BTreeMap<String, LoadedTask> = BTreeMap::new();
    for (name, stay) in [("remembering", true), ("ordinary", false)] {
        tasks.insert(
            name.into(),
            loaded(TaskEntry {
                root: root.path().to_owned(),
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                once_per_checkout: stay.then_some(true),
                when: Some(vec!["team.stage=Done".into()]),
                ..Default::default()
            }),
        );
    }
    std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
    std::fs::write(
        root.path().join(".rimz/team/blackboard.md"),
        "Stage: Done\n",
    )
    .unwrap();
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &tasks
            .keys()
            .map(|name| (name.clone(), seconds_before(now.timestamp(), 60)))
            .collect::<BTreeMap<_, _>>(),
    )
    .unwrap();
    let pass = || {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        )
    };
    let record = super::super::task_record::path();
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(&record, "malformed").unwrap();
    assert!(pass().is_empty());
    std::fs::remove_file(&record).unwrap();
    assert_eq!(pass(), vec!["ordinary", "remembering"]);
}

#[test]
fn worktree_conditions_select_the_checkout_and_skip_ledgered_edges() {
    let (_root, tasks, owned) = worktree_tasks(None);
    let now = zdt(2026, 6, 24, 8, 0, 0);
    for checkout in &owned {
        std::fs::create_dir_all(checkout.join(".rimz/team")).unwrap();
    }
    std::fs::write(owned[0].join(".rimz/team/blackboard.md"), "Stage: Done\n").unwrap();
    std::fs::write(owned[1].join(".rimz/team/blackboard.md"), "Stage: Review\n").unwrap();
    let mut records = TaskRecords::empty();
    for stage in [None, Some("Review"), Some("Done")] {
        if let Some(stage) = stage {
            std::fs::write(
                owned[0].join(".rimz/team/blackboard.md"),
                format!("Stage: {stage}\n"),
            )
            .unwrap();
        }
        let scoped = scoped_tasks(&tasks, &records, &owned).active;
        assert_eq!(scoped.len(), if records.tasks.is_empty() { 2 } else { 1 });
        let planned: BTreeMap<_, _> = scoped
            .iter()
            .map(|(key, scoped)| (key.clone(), scoped.task.clone()))
            .collect();
        let windows = when::WindowReadings::new(None, now.timestamp());
        let expr = when::WhenExpr::parse(&["team.stage=Done".into()]).unwrap();
        let verdicts = scoped
            .iter()
            .map(|(key, scoped)| {
                (
                    key.clone(),
                    when::evaluate(
                        &expr,
                        scoped.checkout.as_deref().unwrap(),
                        None,
                        None,
                        None,
                        &windows,
                    ),
                )
            })
            .collect();
        let (_, stamps, _, _) = plan(
            &planned,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &now,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
        );
        let (actions, _, _, _) = plan(
            &planned,
            &stamps,
            &BTreeMap::new(),
            &now,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &verdicts,
            &BTreeSet::new(),
        );
        if records.tasks.is_empty() {
            assert_eq!(actions.len(), 1);
            assert_eq!(actions[0].1, Action::Fire);
            assert_eq!(scoped[&actions[0].0].checkout.as_ref(), Some(&owned[0]));
            records = holding(&tasks[NAME], &owned[0], ScopeKind::Worktree);
        } else {
            assert!(actions.is_empty());
            assert!(
                scoped
                    .values()
                    .all(|task| task.checkout.as_ref() != Some(&owned[0]))
            );
        }
    }
}

#[test]
fn worktree_retries_use_each_checkouts_last_fire() {
    let (_root, tasks, owned) = worktree_tasks(None);
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let scoped = scoped_tasks(&tasks, &Default::default(), &owned).active;
    let planned = scoped
        .iter()
        .map(|(key, scope)| (key.clone(), scope.task.clone()))
        .collect();
    let mut stamps = BTreeMap::new();
    let mut states = BTreeMap::new();
    let mut verdicts = BTreeMap::new();
    for (key, scope) in &scoped {
        stamps.insert(
            key.clone(),
            seconds_before(
                now.timestamp(),
                if scope.checkout.as_ref() == Some(&owned[0]) {
                    300
                } else {
                    299
                },
            ),
        );
        states.insert(
            key.clone(),
            WhenState {
                fingerprint: Some(("team.stage=Done".into(), None, scope.task.entry().run_dir())),
                since: seconds_before(now.timestamp(), 600),
                fired: true,
            },
        );
        verdicts.insert(
            key.clone(),
            Verdict {
                truth: Some(true),
                readings: BTreeMap::new(),
                unread: Default::default(),
            },
        );
    }
    let (actions, next_stamps, _, _) = plan(
        &planned,
        &stamps,
        &BTreeMap::new(),
        &now,
        &states,
        &BTreeMap::new(),
        &verdicts,
        &BTreeSet::new(),
    );
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].1, Action::Fire);
    assert_eq!(scoped[&actions[0].0].checkout.as_ref(), Some(&owned[0]));
    for (key, scope) in &scoped {
        assert_eq!(
            next_stamps[key],
            if scope.checkout.as_ref() == Some(&owned[0]) {
                now.timestamp()
            } else {
                stamps[key]
            }
        );
    }
}

#[test]
fn worktree_holds_have_independent_clocks() {
    let (_root, tasks, owned) = worktree_tasks(Some("30m"));
    let now = zdt(2026, 6, 24, 8, 0, 0);
    let scoped = scoped_tasks(&tasks, &Default::default(), &owned).active;
    assert_eq!(scoped.len(), 2);
    let planned: BTreeMap<_, _> = scoped
        .iter()
        .map(|(key, scoped)| (key.clone(), scoped.task.clone()))
        .collect();
    let (_, mut stamps, mut states, _) = plan(
        &planned,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &now,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
    );
    for (minute, expected) in [
        (0, vec![]),
        (20, vec![]),
        (30, vec![&owned[0]]),
        (50, vec![&owned[0], &owned[1]]),
    ] {
        let tick = zdt(2026, 6, 24, 8, minute, 0);
        let verdicts = scoped
            .iter()
            .map(|(key, scope)| {
                (
                    key.clone(),
                    Verdict {
                        truth: Some(minute >= 20 || scope.checkout.as_ref() == Some(&owned[0])),
                        readings: BTreeMap::new(),
                        unread: Default::default(),
                    },
                )
            })
            .collect();
        let (actions, next_stamps, next_states, _) = plan(
            &planned,
            &stamps,
            &BTreeMap::new(),
            &tick,
            &states,
            &BTreeMap::new(),
            &verdicts,
            &BTreeSet::new(),
        );
        assert!(actions.iter().all(|(_, action)| *action == Action::Fire));
        assert_eq!(
            actions
                .iter()
                .map(|(key, _)| scoped[key].checkout.as_ref().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        stamps = next_stamps;
        states = next_states;
    }
}

#[test]
fn condition_write_failure_preserves_clock_fires() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::condition_write_failure_preserves_clock_fires",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    std::fs::create_dir(when_state_path(&runtime)).unwrap();
    std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
    std::fs::write(
        root.path().join(".rimz/team/blackboard.md"),
        "Stage: Plan\n",
    )
    .unwrap();
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([("clock".to_owned(), prior), ("condition".to_owned(), prior)]),
    )
    .unwrap();
    let entry = TaskEntry {
        root: root.path().to_owned(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        ..TaskEntry::default()
    };
    let tasks = BTreeMap::from([
        (
            "clock".to_owned(),
            loaded(TaskEntry {
                cron: Some("5 8 * * *".to_owned()),
                ..entry.clone()
            }),
        ),
        (
            "condition".to_owned(),
            loaded(TaskEntry {
                when: Some(vec!["!team.stage=Done".to_owned()]),
                ..entry
            }),
        ),
    ]);
    for task in tasks.values() {
        assert!(task.trigger().is_ok(), "{:?}", task.trigger());
    }
    assert_eq!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None
        ),
        vec!["clock"]
    );
    std::fs::remove_dir(when_state_path(&runtime)).unwrap();
    assert_eq!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks,
            &now,
            LoopRunHost::Detached,
            None
        ),
        vec!["condition"]
    );
}

#[test]
fn window_condition_reads_the_provider_window_under_the_elder() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::window_condition_reads_the_provider_window_under_the_elder",
    ) {
        return;
    }
    use crate::agents::{
        AgentRateLimits, RateLimitCacheEntry, RateLimitWindow, RateLimitsCache, WindowSpan,
    };

    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let publish = |used| {
        write_temp_then_rename_cache(
            &RateLimitsCache::shared_path(&runtime),
            &RateLimitsCache {
                entries: BTreeMap::from([(
                    "claude@default".parse().unwrap(),
                    RateLimitCacheEntry {
                        limits: AgentRateLimits {
                            windows: vec![RateLimitWindow {
                                used_percentage: Some(used),
                                resets_at: Some(seconds_before(now.timestamp(), -3_600)),
                                duration_mins: Some(WindowSpan::FiveHour.minutes()),
                                ..RateLimitWindow::default()
                            }],
                        },
                        ..Default::default()
                    },
                )]),
                ..Default::default()
            },
        )
        .unwrap();
    };
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &one(seconds_before(now.timestamp(), 60)),
    )
    .unwrap();
    let tasks = one(loaded(TaskEntry {
        root: root.path().to_owned(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["window.5h.left>=40".to_owned()]),
        provider: Some(crate::ids::AgentKind::new_unchecked("claude")),
        ..TaskEntry::default()
    }));
    let tick = || {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        )
    };
    publish(92);
    assert!(tick().is_empty());
    publish(10);
    assert_eq!(tick(), vec![NAME]);
}

#[test]
fn window_conditions_read_each_tasks_own_account_in_one_pass() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::window_conditions_read_each_tasks_own_account_in_one_pass",
    ) {
        return;
    }
    use crate::agents::{
        AgentRateLimits, RateLimitCacheEntry, RateLimitWindow, RateLimitsCache, WindowSpan,
    };

    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let entry = |used| RateLimitCacheEntry {
        limits: AgentRateLimits {
            windows: vec![RateLimitWindow {
                used_percentage: Some(used),
                resets_at: Some(seconds_before(now.timestamp(), -3_600)),
                duration_mins: Some(WindowSpan::FiveHour.minutes()),
                ..RateLimitWindow::default()
            }],
        },
        ..Default::default()
    };
    let prior = seconds_before(now.timestamp(), 60);
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([("pinned".to_owned(), prior), ("room".to_owned(), prior)]),
    )
    .unwrap();
    let task = |account: Option<&str>| {
        loaded(TaskEntry {
            root: root.path().to_owned(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            when: Some(vec!["window.5h.left>=40".to_owned()]),
            provider: Some(crate::ids::AgentKind::new_unchecked("claude")),
            account: account.map(|name| name.parse().unwrap()),
            ..TaskEntry::default()
        })
    };
    let tasks = BTreeMap::from([
        ("pinned".to_owned(), task(Some("work"))),
        ("room".to_owned(), task(None)),
    ]);
    for (room_used, work_used, fired) in [(92, 10, "pinned"), (10, 92, "room")] {
        write_temp_then_rename_cache(
            &RateLimitsCache::shared_path(&runtime),
            &RateLimitsCache {
                entries: BTreeMap::from([
                    ("claude@default".parse().unwrap(), entry(room_used)),
                    ("claude@work".parse().unwrap(), entry(work_used)),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        std::fs::remove_file(when_state_path(&runtime)).ok();
        assert_eq!(
            fire_tasks(
                &runtime,
                Some(root.path()),
                tasks.clone(),
                &now,
                LoopRunHost::Detached,
                None,
            ),
            vec![fired]
        );
    }
}

fn condition_state(hold: Option<u64>, since: Timestamp, fired: bool) -> WhenState {
    WhenState {
        fingerprint: Some((
            "team.stage=Done".to_owned(),
            hold.map(std::time::Duration::from_secs),
            TaskEntry::default().run_dir(),
        )),
        since,
        fired,
    }
}

#[test]
fn condition_replacement_resets_fired_and_hold_state() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 29 * 60);
    for hold in [None, Some("30m")] {
        let (_, _, old) = condition_tick(hold, Some(prior), None, Some(true), false, &now);
        for change in ["expression", "hold", "scope", "legacy"] {
            let mut entry = TaskEntry {
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                when: Some(vec!["team.stage=Done".to_owned()]),
                hold: hold.map(str::to_owned),
                ..TaskEntry::default()
            };
            let mut old = old.clone();
            old.get_mut(NAME).unwrap().since = prior;
            match change {
                "expression" => entry.when = Some(vec!["ci=passed".to_owned()]),
                "hold" => entry.hold = Some("31m".to_owned()),
                "scope" => entry.dir = Some(PathBuf::from("/another-checkout")),
                "legacy" => {
                    old = serde_json::from_value(serde_json::json!({
                        NAME: {"since": prior, "fired": hold.is_none()}
                    }))
                    .unwrap();
                }
                _ => unreachable!(),
            }
            let should_fire = entry.hold.is_none();
            let (actions, _, states, _) = plan(
                &one(loaded(entry)),
                &one(prior),
                &BTreeMap::new(),
                &now,
                &old,
                &BTreeMap::new(),
                &one(Verdict {
                    truth: Some(true),
                    readings: BTreeMap::new(),
                    unread: Default::default(),
                }),
                &BTreeSet::new(),
            );
            assert_eq!(states[NAME].since, now.timestamp(), "{change}");
            assert_eq!(states[NAME].fired, should_fire, "{change}");
            assert_eq!(actions.len(), usize::from(should_fire), "{change}");
        }
    }
}

/// A `when` self wait checks in once, `timeout` after it arms, while it has not fired; a
/// re-armed row checks in again, and a loop row never does.
/// A watch's first tick past its check-in time reads no condition (it stamps the row), so it
/// sends no check-in; the next tick finds the condition met and fires the wake alone.
#[test]
fn a_watch_past_its_check_in_sends_none_before_a_tick_reads_it_unmet() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::a_watch_past_its_check_in_sends_none_before_a_tick_reads_it_unmet",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let now = zdt(2026, 6, 24, 8, 30, 0);
    let (runtime, tasks) = stage_watch(root.path(), "Done", &now);
    let tick = || {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        )
    };
    let sent = || -> BTreeMap<String, Timestamp> {
        crate::disk::atomic::read_json_cache(&check_in_path(&runtime))
    };
    let first = tick();
    let sent_first = sent();
    let second = tick();
    assert_eq!(
        (first, sent_first, second, sent()),
        (
            Vec::<String>::new(),
            BTreeMap::new(),
            vec![NAME.to_owned()],
            BTreeMap::new()
        )
    );
}

/// A due check-in whose fire fails to start is not recorded as sent, so the next tick sends it.
#[test]
fn a_check_in_whose_fire_fails_to_start_goes_on_the_next_tick() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::a_check_in_whose_fire_fails_to_start_goes_on_the_next_tick",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let now = zdt(2026, 6, 24, 8, 30, 0);
    let (runtime, tasks) = stage_watch(root.path(), "Review", &now);
    let tick = |fail: bool| {
        crate::child_process::FAIL_DETACHED_RIMZ.set(fail);
        let fired = fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        );
        // Keyed by the row's task id, which the failed start's history record bound.
        let sent: BTreeMap<String, Timestamp> =
            crate::disk::atomic::read_json_cache(&check_in_path(&runtime));
        (fired, sent.into_values().collect::<Vec<_>>())
    };
    let armed_at = tasks[NAME].entry().wait_meta.as_ref().unwrap().armed_at;
    assert_eq!(
        [tick(false), tick(true), tick(false)],
        [
            (Vec::new(), Vec::new()),
            (Vec::new(), Vec::new()),
            (vec![NAME.to_owned()], vec![armed_at]),
        ]
    );
}

/// A watch for `team.stage=<stage>`, armed 40 minutes before `now` with a 30-minute check-in,
/// in the room at `root` whose blackboard reads `blackboard`.
fn stage_watch(
    root: &Path,
    blackboard: &str,
    now: &ZonedDateTime,
) -> (RuntimePaths, BTreeMap<String, LoadedTask>) {
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(root), root).unwrap();
    runtime.ensure_dirs().unwrap();
    std::fs::create_dir_all(root.join(".rimz/team")).unwrap();
    std::fs::write(
        root.join(".rimz/team/blackboard.md"),
        format!("Stage: {blackboard}\n"),
    )
    .unwrap();
    let tasks = one(loaded_from(
        TaskEntry {
            root: root.to_owned(),
            when: Some(vec!["team.stage=Done".to_owned()]),
            timeout: Some("30m".to_owned()),
            wait: Some(crate::config::TaskTarget {
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                session: "session".into(),
                handle: "@coder".to_owned(),
            }),
            wait_meta: Some(crate::config::WaitMeta {
                armed_at: seconds_before(now.timestamp(), 40 * 60),
                delay: None,
                reader: None,
                joined_until: None,
            }),
            ..TaskEntry::default()
        },
        TaskSource::Instance,
    ));
    (runtime, tasks)
}

/// A watch past its `expires` that reads unmet plans one expiry and latches, so the ticks after
/// it plan none and no check-in follows; one that reads true at that tick fires as met, and one not
/// yet past it plans nothing.
#[test]
fn a_watch_past_its_timeout_expires_once_unless_it_reads_true() {
    let now = zdt(2026, 6, 24, 8, 30, 0);
    let armed_at = seconds_before(now.timestamp(), 30 * 60);
    let watch = |expires: Timestamp| {
        loaded_from(
            TaskEntry {
                root: PathBuf::from("/repo"),
                when: Some(vec!["pr=merged".to_owned()]),
                expires: Some(expires),
                wait: Some(crate::config::TaskTarget {
                    kind: crate::ids::AgentKind::new_unchecked("claude"),
                    session: "session".into(),
                    handle: "@coder".to_owned(),
                }),
                wait_meta: Some(crate::config::WaitMeta {
                    armed_at,
                    delay: None,
                    reader: None,
                    joined_until: None,
                }),
                ..TaskEntry::default()
            },
            TaskSource::Instance,
        )
    };
    let reads = |truth: bool| {
        one(Verdict {
            truth: Some(truth),
            readings: BTreeMap::new(),
            unread: BTreeMap::new(),
        })
    };
    let tick = |task: &LoadedTask, states: &BTreeMap<String, WhenState>, truth: bool| {
        let (actions, stamps, next_states, _) = plan(
            &one(task.clone()),
            &one(armed_at),
            &BTreeMap::new(),
            &now,
            states,
            &BTreeMap::new(),
            &reads(truth),
            &BTreeSet::new(),
        );
        (actions, stamps, next_states)
    };
    for (case, expires, truth, expected) in [
        (
            "due",
            now.timestamp(),
            false,
            vec![(NAME.to_owned(), Action::Expire)],
        ),
        (
            "met",
            now.timestamp(),
            true,
            vec![(NAME.to_owned(), Action::Fire)],
        ),
        ("early", seconds_before(now.timestamp(), -1), false, vec![]),
    ] {
        let task = watch(expires);
        let (actions, _, states) = tick(&task, &BTreeMap::new(), truth);
        assert_eq!(actions, expected, "{case}");
        if case != "due" {
            continue;
        }
        let (again, _, kept) = tick(&task, &states, false);
        assert_eq!(again, vec![], "an expired watch expires once");
        let (third, _, _) = tick(&task, &kept, false);
        assert_eq!(third, vec![], "the latch outlives a tick that reads unmet");
        let (due, _) = check_ins(
            &one(task.clone()),
            &reads(false),
            &BTreeMap::new(),
            &states,
            &BTreeMap::new(),
            &BTreeMap::new(),
            now.timestamp(),
        );
        assert_eq!(due, vec![], "an expired watch sends no check-in");
        let readings = BTreeMap::from([
            ("ci".to_owned(), Some("none".to_owned())),
            ("pr".to_owned(), None),
        ]);
        let signal = when_signal(
            &task,
            NAME,
            now.timestamp(),
            readings.clone(),
            |elapsed_ms| WatchVerdict::TimedOut { elapsed_ms },
        )
        .unwrap();
        assert_eq!(signal.watch.unwrap().readings, readings);
    }
}

#[test]
fn a_watch_checks_in_once_at_its_due_time() {
    let now = zdt(2026, 6, 24, 8, 30, 0);
    let armed_at = seconds_before(now.timestamp(), 30 * 60);
    let watch = |timeout: &str, armed_at: Timestamp| {
        loaded_from(
            TaskEntry {
                root: PathBuf::from("/repo"),
                when: Some(vec!["pr=merged".to_owned()]),
                timeout: Some(timeout.to_owned()),
                wait: Some(crate::config::TaskTarget {
                    kind: crate::ids::AgentKind::new_unchecked("claude"),
                    session: "session".into(),
                    handle: "@coder".to_owned(),
                }),
                wait_meta: Some(crate::config::WaitMeta {
                    armed_at,
                    delay: None,
                    reader: None,
                    joined_until: None,
                }),
                ..TaskEntry::default()
            },
            TaskSource::Instance,
        )
    };
    let fired = WhenState {
        fingerprint: Some((
            "pr=merged".to_owned(),
            None,
            watch("30m", armed_at).entry().run_dir(),
        )),
        since: armed_at,
        fired: true,
    };
    let loop_row = loaded(TaskEntry {
        when: Some(vec!["pr=merged".to_owned()]),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        ..TaskEntry::default()
    });
    let earlier = seconds_before(armed_at, 60);
    let paused = BTreeMap::from([(
        watch("30m", armed_at).key(NAME),
        until(seconds_before(now.timestamp(), -60)),
    )]);
    for (case, task, stamped, arming, states, sent, due) in [
        ("due", watch("30m", armed_at), true, None, None, None, true),
        (
            "early",
            watch("31m", armed_at),
            true,
            None,
            None,
            None,
            false,
        ),
        (
            "sent",
            watch("30m", armed_at),
            true,
            None,
            None,
            Some(armed_at),
            false,
        ),
        (
            "re-armed",
            watch("30m", armed_at),
            true,
            None,
            None,
            Some(earlier),
            true,
        ),
        (
            "unseen",
            watch("30m", armed_at),
            false,
            None,
            None,
            None,
            false,
        ),
        (
            "paused",
            watch("30m", armed_at),
            true,
            Some(&paused),
            None,
            None,
            false,
        ),
        (
            "fired",
            watch("30m", armed_at),
            true,
            None,
            Some(fired.clone()),
            None,
            false,
        ),
        ("loop row", loop_row.clone(), true, None, None, None, false),
        // A clock stepped back reads no time since arming, not its absolute value.
        (
            "clock behind",
            watch("30m", seconds_before(now.timestamp(), -40 * 60)),
            true,
            None,
            None,
            None,
            false,
        ),
    ] {
        let (names, next) = check_ins(
            &one(task),
            &if stamped {
                one(Verdict {
                    truth: Some(false),
                    readings: BTreeMap::new(),
                    unread: BTreeMap::new(),
                })
            } else {
                BTreeMap::new()
            },
            arming.unwrap_or(&BTreeMap::new()),
            &states.map(one).unwrap_or_default(),
            &BTreeMap::new(),
            &sent.map(one).unwrap_or_default(),
            now.timestamp(),
        );
        assert_eq!(
            names,
            if due {
                vec![(NAME.to_owned(), armed_at)]
            } else {
                Vec::new()
            },
            "{case}"
        );
        // A due check-in joins the sent ones only once its fire starts.
        let kept = sent == Some(armed_at);
        assert_eq!(
            next,
            if kept { one(armed_at) } else { BTreeMap::new() },
            "{case}"
        );
    }
    let readings = BTreeMap::from([
        ("ci".to_owned(), Some("none".to_owned())),
        ("pr".to_owned(), None),
    ]);
    let signal = when_signal(
        &watch("30m", armed_at),
        NAME,
        now.timestamp(),
        readings.clone(),
        |elapsed_ms| WatchVerdict::NotMet { elapsed_ms },
    )
    .unwrap();
    assert_eq!(signal.watch.unwrap().readings, readings);
}

type ConditionTickPlan = (
    Vec<(String, Action)>,
    BTreeMap<String, Timestamp>,
    BTreeMap<String, WhenState>,
);

fn condition_tick(
    hold: Option<&str>,
    stamp: Option<Timestamp>,
    state: Option<WhenState>,
    verdict: Option<bool>,
    paused: bool,
    now: &ZonedDateTime,
) -> ConditionTickPlan {
    let task = loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["team.stage=Done".to_owned()]),
        hold: hold.map(str::to_owned),
        ..TaskEntry::default()
    });
    let arming = if paused {
        BTreeMap::from([(task.key(NAME), until(seconds_before(now.timestamp(), -60)))])
    } else {
        BTreeMap::new()
    };
    let (actions, stamps, states, _) = plan(
        &one(task),
        &stamp.map(one).unwrap_or_default(),
        &arming,
        now,
        &state.map(one).unwrap_or_default(),
        &BTreeMap::new(),
        &verdict
            .map(|ok| {
                one(Verdict {
                    truth: Some(ok),
                    readings: BTreeMap::new(),
                    unread: Default::default(),
                })
            })
            .unwrap_or_default(),
        &BTreeSet::new(),
    );
    (actions, stamps, states)
}

#[test]
fn conditions_retry_at_five_minutes_until_a_fire_holds_the_checkout() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::conditions_retry_at_five_minutes_until_a_fire_holds_the_checkout",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let now = zdt(2026, 6, 24, 8, 0, 0);
    for stay in [true, false] {
        let tasks = one(loaded(TaskEntry {
            root: root.path().to_owned(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            once_per_checkout: stay.then_some(true),
            // A one-shot named lost retries as a fire; the repeating row keeps the tick's timing.
            repeat: !stay,
            when: Some(vec!["team.stage=Done".into()]),
            ..Default::default()
        }));
        let verdicts = one(Verdict {
            truth: Some(true),
            readings: BTreeMap::new(),
            unread: Default::default(),
        });
        let (_, mut stamps, mut states, _) = plan(
            &tasks,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &now,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeSet::new(),
        );
        for (minute, second, expected) in [
            (0, 0, true),
            (4, 59, false),
            (5, 0, stay),
            (9, 59, false),
            (10, 0, stay),
        ] {
            let tick = zdt(2026, 6, 24, 8, minute, second);
            // Named lost, a row keeps its own retry timing.
            let (actions, next_stamps, next_states, _) = plan(
                &tasks,
                &stamps,
                &BTreeMap::new(),
                &tick,
                &states,
                &BTreeMap::new(),
                &verdicts,
                &BTreeSet::from([NAME.to_owned()]),
            );
            assert_eq!(
                actions,
                if expected {
                    vec![(NAME.into(), Action::Fire)]
                } else {
                    vec![]
                },
                "stay={stay}, {tick}"
            );
            assert_eq!(next_states[NAME].since, now.timestamp());
            assert!(next_states[NAME].fired);
            stamps = next_stamps;
            states = next_states;
        }
        if !stay {
            continue;
        }
        let paths = StatePaths::for_project_root(root.path()).unwrap();
        let runtime = RuntimePaths::for_state(&paths).unwrap();
        crate::disk::atomic::write_temp_then_rename(
            &super::super::task_record::path(),
            &holding(&tasks[NAME], root.path(), ScopeKind::Worktree),
        )
        .unwrap();
        write_temp_then_rename_cache(&state_path(&runtime), &stamps).unwrap();
        write_temp_then_rename_cache(&when_state_path(&runtime), &states).unwrap();
        std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
        std::fs::write(
            root.path().join(".rimz/team/blackboard.md"),
            "Stage: Done\n",
        )
        .unwrap();
        for hour in [9, 10] {
            assert!(
                fire_tasks(
                    &runtime,
                    Some(root.path()),
                    tasks.clone(),
                    &zdt(2026, 6, 24, hour, 0, 0),
                    LoopRunHost::Detached,
                    None
                )
                .is_empty()
            );
        }
    }
}

#[test]
fn condition_first_sight_arms_without_a_verdict() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let (actions, stamps, states) = condition_tick(None, None, None, None, false, &now);
    assert_eq!(actions, vec![(NAME.to_owned(), Action::Arm)]);
    assert_eq!(stamps, one(now.timestamp()));
    assert!(states.is_empty());
}

#[test]
fn condition_true_without_hold_fires_and_stamps() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let (actions, stamps, states) = condition_tick(
        None,
        Some(seconds_before(now.timestamp(), 1)),
        None,
        Some(true),
        false,
        &now,
    );
    assert_eq!(actions, vec![(NAME.to_owned(), Action::Fire)]);
    assert_eq!(stamps, one(now.timestamp()));
    assert_eq!(states, one(condition_state(None, now.timestamp(), true)));
}

#[test]
fn condition_hold_counts_from_first_true_and_fires_at_boundary() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 600);
    let (actions, stamps, states) =
        condition_tick(Some("30m"), Some(prior), None, Some(true), false, &now);
    assert!(actions.is_empty());
    assert_eq!(stamps, one(prior));
    let state = states[NAME].clone();
    assert_eq!(state, condition_state(Some(1800), now.timestamp(), false));
    let early = zdt(2026, 6, 24, 8, 34, 59);
    assert!(
        condition_tick(
            Some("30m"),
            Some(prior),
            Some(state.clone()),
            Some(true),
            false,
            &early
        )
        .0
        .is_empty()
    );
    let boundary = zdt(2026, 6, 24, 8, 35, 0);
    let (actions, stamps, states) = condition_tick(
        Some("30m"),
        Some(prior),
        Some(state),
        Some(true),
        false,
        &boundary,
    );
    assert_eq!(actions, vec![(NAME.to_owned(), Action::Fire)]);
    assert_eq!(stamps, one(boundary.timestamp()));
    assert!(states[NAME].fired);
}

#[test]
fn condition_false_drops_hold_state() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    let (actions, stamps, states) = condition_tick(
        Some("30m"),
        Some(prior),
        Some(condition_state(Some(1800), prior, false)),
        Some(false),
        false,
        &now,
    );
    assert!(states.is_empty());
    assert!(actions.is_empty());
    assert_eq!(stamps, one(prior));
}

#[test]
fn condition_fired_period_does_not_refire() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    let state = condition_state(None, prior, true);
    let (actions, stamps, states) = condition_tick(
        None,
        Some(prior),
        Some(state.clone()),
        Some(true),
        false,
        &now,
    );
    assert_eq!(stamps, one(prior));
    assert!(actions.is_empty());
    assert_eq!(states, one(state));
}

/// A fired one-shot condition named lost fires again only past the grace and on a true
/// reading; a repeating condition named lost never does.
#[test]
fn lost_once_condition_retries_past_the_grace_on_a_true_reading() {
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let since = seconds_before(now.timestamp(), 3600);
    let state = condition_state(None, since, true);
    let lost = BTreeSet::from([NAME.to_owned()]);
    let tick = |once: bool, age: i64, truth: Option<bool>| {
        let (actions, stamps, states, _) = plan(
            &one(loaded(TaskEntry {
                args: vec!["true".to_owned()],
                when: Some(vec!["team.stage=Done".to_owned()]),
                repeat: !once,
                ..TaskEntry::default()
            })),
            &one(seconds_before(now.timestamp(), age)),
            &BTreeMap::new(),
            &now,
            &one(state.clone()),
            &BTreeMap::new(),
            &one(Verdict {
                truth,
                readings: BTreeMap::new(),
                unread: Default::default(),
            }),
            &lost,
        );
        (actions, stamps, states)
    };

    let (actions, stamps, states) = tick(true, FIRE_AT_RETRY_SECS, Some(true));
    assert_eq!(
        actions,
        vec![(NAME.to_owned(), Action::Fire)],
        "a lost runner past the grace is dispatched again"
    );
    assert_eq!(stamps, one(now.timestamp()));
    assert_eq!(
        states,
        one(state.clone()),
        "the latch and hold start are kept"
    );

    let young = seconds_before(now.timestamp(), FIRE_AT_RETRY_SECS - 1);
    let (actions, stamps, states) = tick(true, FIRE_AT_RETRY_SECS - 1, Some(true));
    assert!(actions.is_empty(), "a lost runner inside the grace waits");
    assert_eq!((stamps, states), (one(young), one(state.clone())));

    let old = seconds_before(now.timestamp(), FIRE_AT_RETRY_SECS);
    let (actions, stamps, states) = tick(true, FIRE_AT_RETRY_SECS, Some(false));
    assert!(
        actions.is_empty() && states.is_empty(),
        "false drops the latch"
    );
    assert_eq!(stamps, one(old));
    let (actions, _, states) = tick(true, FIRE_AT_RETRY_SECS, None);
    assert!(actions.is_empty(), "unknown holds");
    assert_eq!(states, one(state.clone()));
    let (actions, _, states) = tick(false, FIRE_AT_RETRY_SECS, Some(true));
    assert!(actions.is_empty(), "a repeating condition is not retried");
    assert_eq!(states, one(state));
}

#[test]
fn condition_false_then_true_rearms() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    let (_, _, states) = condition_tick(
        None,
        Some(prior),
        Some(condition_state(None, prior, true)),
        Some(false),
        false,
        &now,
    );
    assert!(states.is_empty());
    let (actions, _, states) = condition_tick(None, Some(prior), None, Some(true), false, &now);
    assert_eq!(actions, vec![(NAME.to_owned(), Action::Fire)]);
    assert!(states[NAME].fired);
}

#[test]
fn condition_unknown_of_any_cause_holds_the_stamp_and_clock_and_false_drops_them() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    let state = condition_state(None, seconds_before(now.timestamp(), 120), false);
    let tasks = one(loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["team.stage=Done".to_owned()]),
        ..TaskEntry::default()
    }));
    let tick = |truth: Option<bool>, unread: &[(&str, &str)]| {
        let (actions, stamps, states, _) = plan(
            &tasks,
            &one(prior),
            &BTreeMap::new(),
            &now,
            &one(state.clone()),
            &BTreeMap::new(),
            &one(Verdict {
                truth,
                readings: BTreeMap::new(),
                unread: unread
                    .iter()
                    .map(|(key, reason)| ((*key).to_owned(), (*reason).to_owned()))
                    .collect(),
            }),
            &BTreeSet::new(),
        );
        (actions, stamps, states)
    };
    // A forge key held unread and a stage or window that reads nothing are both unknown.
    for unread in [
        &[("ci", "probed before the last fire or first sight")][..],
        &[],
    ] {
        let (actions, stamps, states) = tick(None, unread);
        assert!(actions.is_empty(), "{unread:?}");
        assert_eq!(stamps, one(prior), "{unread:?}");
        assert_eq!(states, one(state.clone()), "{unread:?}");
    }
    let (actions, stamps, states) = tick(Some(false), &[]);
    assert!(actions.is_empty());
    assert_eq!(stamps, one(prior));
    assert!(states.is_empty(), "false drops the clock");
    // Kleene truth decides: an unread key under a true disjunction does not veto the fire.
    let (actions, stamps, states) = tick(
        Some(true),
        &[("ci", "probed before the last fire or first sight")],
    );
    assert_eq!(actions, vec![(NAME.to_owned(), Action::Fire)]);
    assert_eq!(stamps, one(now.timestamp()));
    assert_eq!(states[NAME].since, state.since);
    assert!(states[NAME].fired);
}

#[test]
fn forge_conditions_hold_until_a_successful_probe_at_or_after_the_fire_stamp() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::forge_conditions_hold_until_a_successful_probe_at_or_after_the_fire_stamp",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let stamp = seconds_before(now.timestamp(), 60);
    let entry = TaskEntry {
        root: root.path().to_owned(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["!ci=failed".to_owned()]),
        ..TaskEntry::default()
    };
    let scope = entry.run_dir().to_string_lossy().into_owned();
    let held = WhenState {
        fingerprint: Some(("!ci=failed".into(), None, entry.run_dir())),
        since: seconds_before(now.timestamp(), 120),
        fired: false,
    };
    let tasks = one(loaded(entry));
    let probe = |at: Timestamp, ok: bool| {
        write_temp_then_rename_cache(
            &runtime.pr_state_path(),
            &serde_json::json!({
                "path_repos": {&scope: "repo"},
                "repos": {"repo": {"ok": ok, "refreshed_at_ms": at.as_millisecond()}},
                "branch_ci": {&scope: "passing"},
            }),
        )
        .unwrap();
        Some(CiSource::read(&runtime))
    };
    let tick = |source: Option<CiSource>| {
        write_temp_then_rename_cache(&state_path(&runtime), &one(stamp)).unwrap();
        write_temp_then_rename_cache(&when_state_path(&runtime), &one(held.clone())).unwrap();
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            source.as_ref(),
        )
    };
    for (label, source) in [
        ("no source", None),
        (
            "probed before the stamp",
            probe(seconds_before(stamp, 1), true),
        ),
        ("latest probe failed", probe(now.timestamp(), false)),
    ] {
        assert!(tick(source).is_empty(), "{label}");
        assert_eq!(last_stamps(&runtime), one(stamp), "{label}");
        assert_eq!(last_when_states(&runtime), one(held.clone()), "{label}");
    }
    assert_eq!(tick(probe(stamp, true)), vec![NAME]);
    let states = last_when_states(&runtime);
    assert_eq!(states[NAME].since, held.since);
    assert!(states[NAME].fired);
}

#[test]
fn worktree_inspection_holds_a_forge_condition_probed_before_its_fire_stamp() {
    let temp = tempfile::tempdir().unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "initial"]);
    let checkout = temp.path().join("lane");
    git(
        &repo,
        &["worktree", "add", "-qb", "lane", checkout.to_str().unwrap()],
    );
    // Discovery reports git's resolved path, which keys the probe and the fire stamp.
    let checkout = checkout.canonicalize().unwrap();
    let marker = crate::worktree::WorktreeMarker {
        loop_fire: None,
        external: None,
        version: 4,
        name: "lane".into(),
        branch: "lane".into(),
        base_branch: Some("main".into()),
        from_pr: None,
        base_ref: "main".into(),
        repo_root: repo.clone(),
        worktree_path: checkout.clone(),
        created_at: Timestamp::now(),
        pr_head: None,
    };
    let git_dir = PathBuf::from(git(&checkout, &["rev-parse", "--absolute-git-dir"]));
    std::fs::write(
        git_dir.join("rimz-worktree.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&repo), &repo).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = zdt(2026, 6, 24, 8, 5, 0).timestamp();
    let stamp = seconds_before(now, 60);
    let task = loaded(TaskEntry {
        root: repo.clone(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["ci=none".to_owned()]),
        each_worktree: true,
        ..TaskEntry::default()
    });
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([(scope_key(NAME, &checkout), stamp)]),
    )
    .unwrap();
    let lane = checkout.to_string_lossy().into_owned();
    let inspect = |probed: Timestamp| {
        write_temp_then_rename_cache(
            &runtime.pr_state_path(),
            &serde_json::json!({
                "path_repos": {&lane: "repo"},
                "repos": {"repo": {"ok": true, "refreshed_at_ms": probed.as_millisecond()}},
                "branch_ci": {},
            }),
        )
        .unwrap();
        let rows = super::super::fanout::inspect(
            NAME,
            &task,
            &runtime,
            &Default::default(),
            Some(&CiSource::read(&runtime)),
            now,
        )
        .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.into_iter().next().unwrap().state
    };
    // A fresh probe that found no CI reads `none`; a stale one leaves `ci` unread, so unknown.
    let super::super::fanout::CheckoutState::Unknown { verdict } =
        inspect(seconds_before(stamp, 1))
    else {
        panic!("a probe before the fire stamp leaves the checkout unknown");
    };
    assert_eq!(verdict.truth, None);
    assert_eq!(
        verdict.unread,
        BTreeMap::from([(
            "ci".into(),
            "probed before the last fire or first sight".into()
        )])
    );
    assert!(matches!(
        inspect(stamp),
        super::super::fanout::CheckoutState::Ready { .. }
    ));
}

#[test]
fn fanout_inspect_reads_fired_from_durable_latch_and_runtime_cache() {
    let temp = tempfile::tempdir().unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "initial"]);
    let add_worktree = |name: &str, stage: &str| {
        let checkout = temp.path().join(name);
        git(
            &repo,
            &["worktree", "add", "-qb", name, checkout.to_str().unwrap()],
        );
        let checkout = checkout.canonicalize().unwrap();
        let marker = crate::worktree::WorktreeMarker {
            loop_fire: None,
            external: None,
            version: 4,
            name: name.into(),
            branch: name.into(),
            base_branch: Some("main".into()),
            from_pr: None,
            base_ref: "main".into(),
            repo_root: repo.clone(),
            worktree_path: checkout.clone(),
            created_at: Timestamp::now(),
            pr_head: None,
        };
        let git_dir = PathBuf::from(git(&checkout, &["rev-parse", "--absolute-git-dir"]));
        std::fs::write(
            git_dir.join("rimz-worktree.json"),
            serde_json::to_vec(&marker).unwrap(),
        )
        .unwrap();
        std::fs::create_dir_all(checkout.join(".rimz/team")).unwrap();
        std::fs::write(
            checkout.join(".rimz/team/blackboard.md"),
            format!("Stage: {stage}\n"),
        )
        .unwrap();
        checkout
    };
    let alpha = add_worktree("alpha", "Done");
    let beta = add_worktree("beta", "Done");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&repo), &repo).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = zdt(2026, 6, 24, 8, 5, 0).timestamp();
    let task = loaded(TaskEntry {
        root: repo.clone(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["team.stage=Done".to_owned()]),
        repeat: true,
        each_worktree: true,
        ..TaskEntry::default()
    });
    let Trigger::Condition { expr, hold } = &task.trigger().as_ref().unwrap().trigger else {
        panic!("expected condition trigger");
    };
    let matching = ConditionLatch::of(expr, *hold, &task.entry().run_dir());
    let mismatched = ConditionLatch {
        when: "team.stage=Review".to_owned(),
        hold: *hold,
        run_dir: task.entry().run_dir(),
    };
    let id = crate::ids::TaskId::new();
    let mut record = task_record::TaskRecord::new(task.binding(NAME));
    record
        .condition_latches
        .insert(task_record::checkout_key(Some(&alpha)), matching);
    record
        .condition_latches
        .insert(task_record::checkout_key(Some(&beta)), mismatched);
    let mut records = TaskRecords::default();
    records.tasks.insert(id.clone(), record);

    let rows = super::super::fanout::inspect(NAME, &task, &runtime, &records, None, now).unwrap();
    let by_name: BTreeMap<_, _> = rows.into_iter().map(|row| (row.name, row.state)).collect();
    match &by_name["alpha"] {
        super::super::fanout::CheckoutState::Fired { since, verdict } => {
            assert_eq!(*since, None);
            assert_eq!(verdict.truth, Some(true));
        }
        other => panic!("durable latch with empty runtime cache must read Fired: {other:?}"),
    }
    assert!(
        matches!(
            by_name["beta"],
            super::super::fanout::CheckoutState::Ready { .. }
        ),
        "mismatched durable latch must stay Ready: {:?}",
        by_name["beta"]
    );

    let fired_at = seconds_before(now, 120);
    let fired_clock = WhenState {
        fingerprint: Some((expr.to_string(), *hold, task.entry().run_dir())),
        since: fired_at,
        fired: true,
    };
    let mut id_states = BTreeMap::new();
    id_states.insert(scope_key(id.as_str(), &beta), fired_clock.clone());
    write_temp_then_rename_cache(&when_state_path(&runtime), &id_states).unwrap();
    let rows = super::super::fanout::inspect(NAME, &task, &runtime, &records, None, now).unwrap();
    let by_name: BTreeMap<_, _> = rows.into_iter().map(|row| (row.name, row.state)).collect();
    match &by_name["beta"] {
        super::super::fanout::CheckoutState::Fired { since, verdict } => {
            assert_eq!(*since, Some(fired_at));
            assert_eq!(verdict.truth, Some(true));
        }
        other => panic!("id-keyed runtime fired clock must read Fired with its since: {other:?}"),
    }

    let empty_records = TaskRecords::default();
    let mut name_states = BTreeMap::new();
    name_states.insert(scope_key(NAME, &beta), fired_clock);
    write_temp_then_rename_cache(&when_state_path(&runtime), &name_states).unwrap();
    let rows =
        super::super::fanout::inspect(NAME, &task, &runtime, &empty_records, None, now).unwrap();
    let by_name: BTreeMap<_, _> = rows.into_iter().map(|row| (row.name, row.state)).collect();
    match &by_name["beta"] {
        super::super::fanout::CheckoutState::Fired { since, verdict } => {
            assert_eq!(*since, Some(fired_at));
            assert_eq!(verdict.truth, Some(true));
        }
        other => panic!("name-keyed runtime fired clock must read Fired with its since: {other:?}"),
    }

    std::fs::write(alpha.join(".rimz/team/blackboard.md"), "Stage: Review\n").unwrap();
    let rows = super::super::fanout::inspect(NAME, &task, &runtime, &records, None, now).unwrap();
    let by_name: BTreeMap<_, _> = rows.into_iter().map(|row| (row.name, row.state)).collect();
    assert!(
        matches!(
            by_name["alpha"],
            super::super::fanout::CheckoutState::Waiting { .. }
        ),
        "false reading must remain Waiting despite durable latch: {:?}",
        by_name["alpha"]
    );
}

#[test]
fn a_task_fired_on_a_true_reading_skips_the_commit_fence_git_reads() {
    // Its row binds `task`, so in the shared home every other test's `task` would key by id.
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::a_task_fired_on_a_true_reading_skips_the_commit_fence_git_reads",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let stamp = seconds_before(now.timestamp(), 60);
    let entry = TaskEntry {
        root: root.path().to_owned(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec!["!ci=failed".to_owned()]),
        ..TaskEntry::default()
    };
    let scope = entry.run_dir().to_string_lossy().into_owned();
    let tasks = one(loaded(entry));
    // The CI verdict describes another commit than the PR head, so the fence holds `ci`.
    write_temp_then_rename_cache(
        &runtime.pr_state_path(),
        &serde_json::json!({
            "path_repos": {&scope: "repo"},
            "repos": {"repo": {"ok": true, "refreshed_at_ms": now.timestamp().as_millisecond()}},
            "branch_ci": {&scope: "passing"},
            "states": {&scope: {
                "state": "open", "ci": "passing", "ci_sha": "aaaaaaa1",
                "open": {"head": "bbbbbbb2"},
            }},
        }),
    )
    .unwrap();
    let source = CiSource::read(&runtime);
    let spawns = |tasks: &BTreeMap<String, LoadedTask>, stamp: Timestamp, fired: bool| {
        let state = WhenState {
            fingerprint: Some((
                tasks[NAME].entry().when.as_ref().unwrap()[0].clone(),
                None,
                tasks[NAME].entry().run_dir(),
            )),
            since: seconds_before(stamp, 60),
            fired,
        };
        if !fired && task_record::path().exists() {
            super::super::task_record_store::mutate(|records| {
                for record in records.tasks.values_mut() {
                    record.condition_latches.clear();
                }
            })
            .unwrap();
        }
        write_temp_then_rename_cache(&state_path(&runtime), &one(stamp)).unwrap();
        write_temp_then_rename_cache(&when_state_path(&runtime), &one(state.clone())).unwrap();
        let before = crate::proc::testkit::spawn_count();
        let fires = fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            Some(&source),
        );
        let spawned = crate::proc::testkit::spawn_count() - before;
        assert!(fires.is_empty(), "fired={fired}");
        // Under the task's id once its row has bound it, under its name before.
        let states = last_when_states(&runtime).into_values().collect::<Vec<_>>();
        assert_eq!(states, vec![state], "fired={fired}");
        spawned
    };
    assert_eq!(
        spawns(&tasks, stamp, true),
        0,
        "a fired task runs no fence git read"
    );
    assert!(
        spawns(&tasks, stamp, false) > 0,
        "before its first fire the fence still reads git"
    );

    // A fired one-shot whose runner is lost retries as a fire, so the fence holds it.
    let once = loaded(TaskEntry {
        root: root.path().to_owned(),
        args: vec!["true".to_owned()],
        when: Some(vec!["ci=passed".to_owned()]),
        ..TaskEntry::default()
    });
    let lost = seconds_before(now.timestamp(), FIRE_AT_RETRY_SECS);
    let _ = run_log::record_transition(
        &once,
        &LoopRunRecord::new(NAME, LoopRunResult::StartFailed, LoopRunMode::Scheduled, 0),
    );
    assert!(
        spawns(&one(once), lost, true) > 0,
        "a lost runner's retry reads the fence and holds on its unread `ci`"
    );
}

#[test]
fn condition_not_live_carries_both_maps() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    let state = condition_state(None, prior, false);
    let (actions, stamps, states) = condition_tick(
        None,
        Some(prior),
        Some(state.clone()),
        Some(false),
        true,
        &now,
    );
    assert_eq!(stamps, one(prior));
    assert_eq!(states, one(state));
    assert!(actions.is_empty());
}

#[test]
fn workflow_tick_advances_leave_the_timer_service_like_loop_runs() {
    let exe = Path::new("/opt/rimz");
    let id = crate::ids::WorkflowRunId::new();
    let advance = crate::harness::workflow_run::advance_args(Path::new("/repo"), &id);
    assert_eq!(
        workflow_advance_command(LoopRunHost::Detached, exe, Path::new("/repo"), &id),
        (exe.as_os_str().to_owned(), advance.clone()),
    );
    let (program, args) =
        workflow_advance_command(LoopRunHost::TransientScope, exe, Path::new("/repo"), &id);
    assert_eq!(program, "systemd-run");
    assert_eq!(&args[..2], ["--user", "--scope"].map(OsString::from));
    assert!(args.ends_with(&advance), "{args:?}");
}

#[test]
fn encoded_signal_carries_its_firing_time_and_unchanged_payload() {
    let signal: Signal = serde_json::from_value(serde_json::json!({
        "name": "build.moved", "source": "cli", "payload": {"from": "a", "to": "b"}
    }))
    .unwrap();
    let fired_at = Timestamp::from_second(1).unwrap();
    let encoded: serde_json::Value =
        serde_json::from_str(&encode_signal(Some((&signal, fired_at))).unwrap().unwrap()).unwrap();
    assert_eq!(encoded["arrived_at"], serde_json::json!(fired_at));
    let decoded: Signal = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded.name, signal.name);
    assert_eq!(decoded.payload, signal.payload);
    assert!(encode_signal(None).unwrap().is_none());
}

#[test]
fn loop_run_hosts_render_precise_argv() {
    let exe = Path::new("/opt/RimZ build/rimz");
    let args = loop_run_args(
        Some(Path::new("/workspace with spaces")),
        NAME,
        Some(r#"{"name":"deploy.done"}"#),
        None,
        None,
    );
    assert_eq!(
        loop_run_command(LoopRunHost::Detached, exe, &args, NAME),
        (exe.as_os_str().to_owned(), args.clone()),
    );
    assert_eq!(
        loop_run_command(LoopRunHost::IsolatedProcessGroup, exe, &args, NAME),
        (exe.as_os_str().to_owned(), args.clone()),
    );
    assert_eq!(
        loop_run_command(LoopRunHost::TransientScope, exe, &args, NAME),
        (
            OsString::from("systemd-run"),
            [
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--description",
                "RimZ loop run task",
                "--",
                "/opt/RimZ build/rimz",
                "--root",
                "/workspace with spaces",
                "loop",
                "run",
                "task",
                "--signal-json",
                r#"{"name":"deploy.done"}"#,
            ]
            .map(OsString::from)
            .to_vec(),
        ),
    );
}

#[test]
fn scope_handoff_requires_observed_distinct_cgroups() {
    for (parent, child) in [
        (
            b"0::/user.slice/loop.service\n".as_slice(),
            b"0::/user.slice/run-test.scope\n".as_slice(),
        ),
        (
            b"1:name=systemd:/user.slice/loop.service\n".as_slice(),
            b"1:name=systemd:/user.slice/run-test.scope\n".as_slice(),
        ),
    ] {
        assert!(cgroup_changed(Some(parent), Some(child)));
        assert!(!cgroup_changed(Some(parent), Some(parent)));
        assert!(!cgroup_changed(Some(parent), None));
        assert!(!cgroup_changed(None, Some(child)));
        assert!(!cgroup_changed(Some(parent), Some(b"")));
        assert!(!cgroup_changed(Some(b""), Some(child)));
    }
    assert!(!cgroup_changed(None, None));
}

#[test]
fn scope_handoff_distinguishes_exit_from_pending_migration() {
    let parent = Some(b"0::/user.slice/loop.service\n".as_slice());
    let scoped = Some(b"0::/user.slice/run-test.scope\n".as_slice());
    for child in [parent, scoped, None, Some(b"".as_slice())] {
        assert_eq!(scope_handoff(parent, child, false), ScopeHandoff::ChildGone);
    }
    for child in [parent, None, Some(b"".as_slice())] {
        assert_eq!(scope_handoff(parent, child, true), ScopeHandoff::Pending);
    }
    assert_eq!(scope_handoff(parent, scoped, true), ScopeHandoff::HandedOff);
    assert_eq!(scope_handoff(None, scoped, true), ScopeHandoff::Pending);
    assert_eq!(scope_handoff(None, None, false), ScopeHandoff::ChildGone);
}

#[test]
fn all_loop_run_hosts_suppress_subprocesses_in_unit_tests() {
    let root = Path::new("/missing-loop-test-root");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(root), root).unwrap();
    for host in [
        LoopRunHost::Detached,
        LoopRunHost::IsolatedProcessGroup,
        LoopRunHost::TransientScope,
    ] {
        assert_eq!(
            spawn_loop_run(
                &runtime,
                &task("/missing-loop-test-root", "* * * * *"),
                Some(root),
                NAME,
                None,
                None,
                None,
                host
            ),
            LaunchOutcome::Started
        );
    }
}

fn one<T>(value: T) -> BTreeMap<String, T> {
    BTreeMap::from([(NAME.to_owned(), value)])
}

#[test]
fn backlog_backstop_paces_failed_spawns_and_does_not_silence_other_tasks() {
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    let at = Timestamp::from_second(100).unwrap();
    let trigger = serde_json::json!({"triggers":[{"arrived_at":at,"signal":null,"absorbed":0}]});
    crate::disk::atomic::write_temp_then_rename(
        &super::super::backlog::path(&paths),
        &serde_json::json!({"version":1,"tasks":{"first":trigger,"second":trigger}}),
    )
    .unwrap();
    let mut calls = Vec::new();
    for seconds in [100, 159, 160] {
        tick_backlog_with(
            &runtime,
            root.path(),
            Timestamp::from_second(seconds).unwrap(),
            |name| {
                calls.push(name.to_owned());
                if name == "first" {
                    Err(std::io::Error::other("spawn failed"))
                } else {
                    Ok(())
                }
            },
        );
    }
    assert_eq!(calls, ["first", "second", "first", "second"]);
}

#[test]
fn backlog_backstop_read_failure_without_prior_state_is_also_paced() {
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    crate::disk::atomic::write_bytes_atomically(&super::super::backlog::path(&paths), b"invalid")
        .unwrap();
    let mut calls = 0;
    tick_backlog_with(
        &runtime,
        root.path(),
        Timestamp::from_second(100).unwrap(),
        |_| {
            calls += 1;
            Ok(())
        },
    );
    let at = Timestamp::from_second(100).unwrap();
    crate::disk::atomic::write_temp_then_rename(&super::super::backlog::path(&paths), &serde_json::json!({"version":1,"tasks":{"busy":{"triggers":[{"arrived_at":at,"signal":null,"absorbed":0}]}}})).unwrap();
    tick_backlog_with(
        &runtime,
        root.path(),
        Timestamp::from_second(159).unwrap(),
        |_| {
            calls += 1;
            Ok(())
        },
    );
    assert_eq!(calls, 0);
    tick_backlog_with(
        &runtime,
        root.path(),
        Timestamp::from_second(160).unwrap(),
        |_| {
            calls += 1;
            Ok(())
        },
    );
    assert_eq!(
        calls, 1,
        "retry a failed room read after the pace, not on every tick"
    );
}

#[test]
fn settle_pace_covers_empty_open_fire_checks() {
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    let mut checks = 0;
    let mut spawns = 0;
    for (seconds, open) in [(100, false), (159, false), (160, true), (219, true)] {
        spawn_settle_with(
            &runtime,
            Timestamp::from_second(seconds).unwrap(),
            || {
                checks += 1;
                open
            },
            || {
                spawns += 1;
            },
        );
    }
    assert_eq!(
        (checks, spawns),
        (2, 1),
        "empty checks and spawns must both wait WORKFLOW_TICK_SECS"
    );

    let blocked_root = tempfile::tempdir().unwrap();
    let blocked_paths = StatePaths::for_project_root(blocked_root.path()).unwrap();
    let blocked_runtime = RuntimePaths::for_state(&blocked_paths).unwrap();
    std::fs::create_dir_all(blocked_runtime.lane_path("loop-settle.json")).unwrap();
    let mut blocked_checks = 0;
    let mut blocked_spawns = 0;
    spawn_settle_with(
        &blocked_runtime,
        Timestamp::from_second(100).unwrap(),
        || {
            blocked_checks += 1;
            true
        },
        || {
            blocked_spawns += 1;
        },
    );
    assert_eq!(
        (blocked_checks, blocked_spawns),
        (0, 0),
        "pace write failure must skip both open-fire evaluation and spawn"
    );
}

fn loaded(entry: TaskEntry) -> LoadedTask {
    LoadedTask::new(NAME, entry, TaskSource::Config)
}

fn loaded_from(entry: TaskEntry, source: TaskSource) -> LoadedTask {
    LoadedTask::new(NAME, entry, source)
}

fn task(root: &str, cron: &str) -> LoadedTask {
    loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: PathBuf::from(root),
        cron: Some(cron.to_owned()),
        ..TaskEntry::default()
    })
}

fn until(stamp: Timestamp) -> Arming {
    Arming {
        enabled: true,
        at: Timestamp::from_second(0).ok(),
        pause_until: Some(stamp),
        strikes: None,
    }
}

/// Durable inputs for one elder tick over a single task. The default is the
/// never-seen, live case.
#[derive(Default)]
struct Tick {
    state: Option<Timestamp>,
    arming: Option<Arming>,
    lost: bool,
}

impl Tick {
    /// A task the elder has already stamped once.
    fn armed(state: Timestamp) -> Self {
        Self {
            state: Some(state),
            ..Self::default()
        }
    }

    fn held(self, arming: Arming) -> Self {
        Self {
            arming: Some(arming),
            ..self
        }
    }

    /// A task whose dispatched runner holds no run lock and recorded nothing.
    fn lost(self) -> Self {
        Self { lost: true, ..self }
    }

    /// The task's action this tick and the stamp carried into the next one.
    fn run(self, task: &LoadedTask, now: &ZonedDateTime) -> (Option<Action>, Option<Timestamp>) {
        let (actions, next, _, _) = plan(
            &one(task.clone()),
            &self.state.map(one).unwrap_or_default(),
            &self
                .arming
                .map(|arming| BTreeMap::from([(task.key(NAME), arming)]))
                .unwrap_or_default(),
            now,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &if self.lost || watcher_lost(task, NAME, self.state, None, now.timestamp()) {
                BTreeSet::from([NAME.to_owned()])
            } else {
                BTreeSet::new()
            },
        );
        (
            actions.first().map(|(_, action)| *action),
            next.get(NAME).copied(),
        )
    }
}

fn arm(stamp: Timestamp) -> (Option<Action>, Option<Timestamp>) {
    (Some(Action::Arm), Some(stamp))
}

fn fire(stamp: Timestamp) -> (Option<Action>, Option<Timestamp>) {
    (Some(Action::Fire), Some(stamp))
}

fn watch_lost(stamp: Timestamp) -> (Option<Action>, Option<Timestamp>) {
    (Some(Action::WatchLost), Some(stamp))
}

fn carry(stamp: Timestamp) -> (Option<Action>, Option<Timestamp>) {
    (None, Some(stamp))
}

/// Arm on first sight, fire once due, otherwise carry the prior stamp. A row
/// the elder cannot schedule leaves no stamp at all.
#[test]
fn plan_arms_fires_and_carries_each_task_state() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let stamp = now.timestamp();
    let due = seconds_before(stamp, 300);
    // Armed on the occurrence itself, so the next one is still ahead.
    let early = stamp;
    let prior = seconds_before(stamp, 600);
    let manual = Arming {
        enabled: false,
        at: Some(stamp),
        pause_until: None,
        strikes: Some(3),
    };
    let every_5m = &task("/repo", "*/5 * * * *");
    // `fire-at` and `cron` together are a time conflict, so this row never parses.
    let malformed = &loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        fire_at: Some(Timestamp::UNIX_EPOCH),
        cron: Some("0 7 * * *".to_owned()),
        ..TaskEntry::default()
    });

    let run = |tick: Tick, task| tick.run(task, &now);
    assert_eq!(run(Tick::default(), every_5m), arm(stamp), "first sight");
    assert_eq!(run(Tick::armed(due), every_5m), fire(stamp), "due");
    assert_eq!(
        run(Tick::armed(early), every_5m),
        carry(early),
        "not yet due"
    );
    assert_eq!(
        run(Tick::default().held(manual), every_5m),
        arm(stamp),
        "armed while paused"
    );
    assert_eq!(
        run(Tick::armed(prior).held(manual), every_5m),
        carry(prior),
        "held by a pause"
    );
    assert_eq!(
        run(Tick::armed(due), malformed),
        (None, None),
        "malformed is skipped"
    );

    // State for a task the catalog no longer holds is dropped, not carried.
    let (actions, next, _, _) = plan(
        &BTreeMap::new(),
        &one(due),
        &BTreeMap::new(),
        &now,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
    );
    assert!(actions.is_empty());
    assert!(next.is_empty());
}

#[test]
fn signal_tasks_only_arm_while_missing_watchers_fire_after_the_grace() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let signal = loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        signal: Some("ci.failed".to_owned()),
        ..TaskEntry::default()
    });
    assert_eq!(Tick::default().run(&signal, &now), arm(now.timestamp()));
    let prior = seconds_before(now.timestamp(), 300);
    assert_eq!(Tick::armed(prior).run(&signal, &now), carry(prior));

    let root = tempfile::tempdir().unwrap();
    let watch = loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: root.path().to_path_buf(),
        watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
        ..TaskEntry::default()
    });
    assert_eq!(Tick::default().run(&watch, &now), arm(now.timestamp()));
    let recent = seconds_before(now.timestamp(), WATCH_LOST_GRACE_SECS);
    assert_eq!(Tick::armed(recent).run(&watch, &now), carry(recent));

    let stale = seconds_before(now.timestamp(), WATCH_LOST_GRACE_SECS + 1);
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).expect("watch runtime");
    std::fs::create_dir_all(&runtime.locks_dir).expect("runtime root");
    let guard = super::super::signal::acquire_watch_lock(&runtime, NAME)
        .unwrap()
        .expect("watch lock");
    assert_eq!(Tick::armed(stale).run(&watch, &now), carry(stale));
    drop(guard);
    assert_eq!(
        Tick::armed(stale).run(&watch, &now),
        watch_lost(now.timestamp())
    );
    let outcome = lost_watch_outcome(&watch, NAME, stale, now.timestamp()).unwrap();
    assert!(outcome.verdict.elapsed_ms() >= WATCH_LOST_GRACE_SECS as u64 * 1_000);
    assert!(outcome.output.is_empty());
    assert_eq!(
        outcome.summary,
        crate::disk::summary::FileSummary::default()
    );
    assert_eq!(
        outcome.output_path,
        Some(super::super::signal::wait_output_path(
            &paths,
            NAME,
            watch.entry()
        ))
    );
    let watch = loaded(TaskEntry {
        wait_meta: Some(crate::config::WaitMeta {
            armed_at: prior,
            delay: None,
            reader: Some("armer".to_owned()),
            joined_until: None,
        }),
        ..watch.entry().clone()
    });
    let path = paths
        .out_reader_dir(Some("armer"))
        .join(format!("{NAME}.output"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "watcher failed before launching command").unwrap();
    let outcome = lost_watch_outcome(&watch, NAME, stale, now.timestamp()).unwrap();
    assert_eq!(
        outcome.output_path.as_deref(),
        Some(path.as_path()),
        "the lost-watcher outcome names the file the armer's watcher wrote"
    );
    assert_eq!(outcome.verdict.elapsed_ms(), 300_000);
    assert_eq!(outcome.output, "watcher failed before launching command");
    assert_eq!(outcome.summary.bytes, 39);
    assert_eq!(outcome.summary.lines, 1);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn invalid_renamed_watcher_signal_does_not_stop_elder_fire() {
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).expect("watch runtime");
    std::fs::create_dir_all(&runtime.locks_dir).expect("runtime root");
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let stale = seconds_before(now.timestamp(), WATCH_LOST_GRACE_SECS + 1);
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([("Renamed".to_owned(), stale), ("valid".to_owned(), stale)]),
    )
    .expect("fire state");
    let watch = |name| {
        LoadedTask::new(
            name,
            TaskEntry {
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                root: root.path().to_path_buf(),
                watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
                ..TaskEntry::default()
            },
            TaskSource::Config,
        )
    };
    let tasks = BTreeMap::from([
        ("Renamed".to_owned(), watch("Renamed")),
        ("valid".to_owned(), watch("valid")),
    ]);

    assert_eq!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks,
            &now,
            LoopRunHost::Detached,
            None,
        ),
        vec!["valid"]
    );
}

/// An ended pause becomes the effective last-fire edge, so a lifted task never replays an
/// occurrence it slept through.
#[test]
fn ended_pause_sets_the_effective_fire_edge() {
    let daily = &loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: PathBuf::from("/repo"),
        cron: Some("0 7 * * *".to_owned()),
        ..TaskEntry::default()
    });
    let slept_through = zdt(2026, 6, 23, 6, 0, 0).timestamp();
    let woke_at_0730 =
        || Tick::armed(slept_through).held(until(zdt(2026, 6, 24, 7, 30, 0).timestamp()));
    assert_eq!(
        woke_at_0730().run(daily, &zdt(2026, 6, 24, 8, 0, 0)),
        carry(slept_through),
        "the 07:00 occurrence crossed while paused is not replayed"
    );
    assert_eq!(
        woke_at_0730().run(daily, &zdt(2026, 6, 25, 7, 0, 0)).0,
        Some(Action::Fire),
        "the next day's occurrence fires normally"
    );
}

#[test]
fn fire_at_fires_once_at_or_after_its_instant_through_a_pause() {
    let at = zdt(2026, 6, 24, 8, 0, 0);
    let instant = &loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: PathBuf::from("/repo"),
        fire_at: Some(at.timestamp()),
        ..TaskEntry::default()
    });
    let early = zdt(2026, 6, 24, 7, 0, 0);
    let late = zdt(2026, 6, 24, 8, 1, 0);
    assert_eq!(
        Tick::default().run(instant, &late),
        fire(late.timestamp()),
        "first sight past the instant fires"
    );
    let days_late = zdt(2026, 6, 27, 8, 0, 0);
    assert_eq!(
        Tick::default().run(instant, &days_late),
        fire(days_late.timestamp()),
        "first sight three days past the instant fires"
    );
    assert_eq!(
        Tick::default().run(instant, &early),
        arm(early.timestamp()),
        "first sight before the instant arms"
    );
    let armed = || Tick::armed(early.timestamp());
    assert_eq!(
        armed().run(instant, &zdt(2026, 6, 24, 7, 59, 59)),
        carry(early.timestamp()),
        "not yet"
    );
    assert_eq!(
        armed().run(instant, &at),
        fire(at.timestamp()),
        "fires at the instant"
    );
    let stamped = || Tick::armed(at.timestamp());
    let grace = zdt(2026, 6, 24, 8, 5, 0);
    let in_grace = zdt(2026, 6, 24, 8, 4, 59);
    assert_eq!(
        stamped().run(instant, &grace),
        carry(at.timestamp()),
        "not again while its runner is live"
    );
    assert_eq!(
        stamped().lost().run(instant, &in_grace),
        carry(at.timestamp()),
        "not again within the grace, even with no runner"
    );
    assert_eq!(
        stamped().lost().run(instant, &grace),
        fire(grace.timestamp()),
        "a lost runner past the grace fires again and stamps now"
    );
    assert_eq!(
        armed().lost().run(instant, &zdt(2026, 6, 24, 7, 59, 59)),
        carry(early.timestamp()),
        "a stamp before the instant is armed, not a lost runner"
    );
    let hourly = &task("/repo", "0 * * * *");
    let half_hour_ago = seconds_before(grace.timestamp(), 1_800);
    assert_eq!(
        Tick::armed(half_hour_ago).lost().run(hourly, &grace),
        carry(half_hour_ago),
        "a periodic row waits for its next occurrence"
    );

    let pause_end = zdt(2026, 6, 24, 9, 0, 0);
    let paused = || armed().held(until(pause_end.timestamp()));
    assert_eq!(
        paused().run(instant, &late),
        carry(early.timestamp()),
        "held while paused"
    );
    let woke = zdt(2026, 6, 24, 9, 1, 0);
    assert_eq!(
        paused().run(instant, &woke),
        fire(woke.timestamp()),
        "paused through the instant fires at the pause end"
    );
    let stranded_paused = || stamped().lost().held(until(pause_end.timestamp()));
    assert_eq!(
        stranded_paused().run(instant, &zdt(2026, 6, 24, 8, 30, 0)),
        carry(at.timestamp()),
        "a lost runner past the grace is carried while paused"
    );
    assert_eq!(
        stranded_paused().run(instant, &woke),
        fire(woke.timestamp()),
        "and fires at the first live tick after the pause"
    );
    assert_eq!(
        Tick::default()
            .held(until(pause_end.timestamp()))
            .run(instant, &late),
        (None, None),
        "first sight past the instant while paused waits unstamped"
    );
}

/// The pass reads a stamped `fire-at` row's runner past the grace: a held run
/// lock or a recorded attempt keeps it carried, and only a `start failed` row
/// since the stamp leaves it lost.
#[test]
fn stranded_fire_at_retries_only_when_its_runner_is_lost() {
    const STRANDED: &str = "stranded-fire-at";
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    std::fs::create_dir_all(&runtime.locks_dir).unwrap();
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let stamp = seconds_before(now.timestamp(), FIRE_AT_RETRY_SECS);
    let task = LoadedTask::new(
        STRANDED,
        TaskEntry {
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            root: root.path().to_path_buf(),
            fire_at: Some(seconds_before(stamp, 60)),
            ..TaskEntry::default()
        },
        TaskSource::Config,
    );
    // The task as `loop add` leaves it: bound, so its stamps and rows are keyed by its id.
    let id = super::super::task_record_store::mutate(|records| {
        records.mint(&task.binding(STRANDED), Timestamp::now())
    })
    .unwrap();
    let key = id.to_string();
    let tasks = BTreeMap::from([(STRANDED.to_owned(), task.clone())]);
    let pass = || {
        write_temp_then_rename_cache(
            &state_path(&runtime),
            &BTreeMap::from([(key.clone(), stamp)]),
        )
        .unwrap();
        let fired = fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        );
        (fired, last_stamps(&runtime)[&key])
    };
    let record = |result| {
        let mut row = LoopRunRecord::new(STRANDED, result, LoopRunMode::Scheduled, 0);
        row.task_id = Some(id.clone());
        let _ = run_log::record_transition(&task, &row);
    };

    let lock = runtime.lock_path(super::super::run_lock::file_name(&key, None));
    let crate::disk::lease::LeaseAttempt::Acquired(held) =
        crate::disk::lease::claim(&lock, |_| Ok(())).unwrap()
    else {
        panic!("the test's run lock is free");
    };
    assert_eq!(pass(), (vec![], stamp), "a held run lock is a live runner");
    drop(held);

    record(LoopRunResult::StartFailed);
    assert_eq!(
        pass(),
        (vec![STRANDED.to_owned()], now.timestamp()),
        "a start failure since the stamp leaves the runner lost"
    );

    record(LoopRunResult::Delivered);
    assert_eq!(
        pass(),
        (vec![], stamp),
        "a recorded attempt since the stamp is not retried"
    );
}

/// A bound watch row past the grace is lost only while its watcher holds no lock: the watcher
/// locks under the row name, never the task id its stamps are keyed by once bound.
#[test]
fn bound_watch_row_is_lost_only_when_its_watcher_lock_is_free() {
    const WATCHED: &str = "bound-watch";
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    std::fs::create_dir_all(&runtime.locks_dir).unwrap();
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let stale = seconds_before(now.timestamp(), WATCH_LOST_GRACE_SECS + 1);
    let task = LoadedTask::new(
        WATCHED,
        TaskEntry {
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            root: root.path().to_path_buf(),
            watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
            ..TaskEntry::default()
        },
        TaskSource::Config,
    );
    // The row as its first fire (a check-in, or the exit runner) leaves it: bound.
    let id = super::super::task_record_store::mutate(|records| {
        records.mint(&task.binding(WATCHED), Timestamp::now())
    })
    .unwrap();
    let key = id.to_string();
    let tasks = BTreeMap::from([(WATCHED.to_owned(), task)]);
    let pass = |stamp_key: &str| {
        write_temp_then_rename_cache(
            &state_path(&runtime),
            &BTreeMap::from([(stamp_key.to_owned(), stale)]),
        )
        .unwrap();
        let fired = fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        );
        (fired, last_stamps(&runtime)[&key])
    };

    let guard = super::super::signal::acquire_watch_lock(&runtime, WATCHED)
        .unwrap()
        .expect("watch lock");
    assert_eq!(
        pass(&key),
        (vec![], stale),
        "a held watch lock under the id key"
    );
    assert_eq!(
        pass(WATCHED),
        (vec![], stale),
        "a held watch lock under the name key"
    );
    drop(guard);
    assert_eq!(
        pass(&key),
        (vec![WATCHED.to_owned()], now.timestamp()),
        "a free watch lock past the grace is a lost watcher"
    );
}

#[test]
fn watch_with_recorded_verdict_recovers_on_first_sight_and_within_grace_only_when_lock_is_free() {
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).expect("watch runtime");
    std::fs::create_dir_all(&runtime.locks_dir).expect("runtime root");
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let recent = seconds_before(now.timestamp(), 5);
    let watch = loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: root.path().to_path_buf(),
        watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at: recent,
            delay: None,
            reader: Some("planner".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    });
    let output = super::super::signal::wait_output_path(&paths, NAME, watch.entry());

    // Without verdict.json, unstamped arms and within-grace carries.
    assert_eq!(Tick::default().run(&watch, &now), arm(now.timestamp()));
    assert_eq!(Tick::armed(recent).run(&watch, &now), carry(recent));

    let recorded = WatchVerdict::Exited {
        code: Some(3),
        elapsed_ms: 420,
    };
    super::super::signal::publish_wait_verdict(&output, recent, &recorded).unwrap();

    // While the watcher still holds its lock, a recorded verdict must not race wait_loop_run.
    let guard = super::super::signal::acquire_watch_lock(&runtime, NAME)
        .unwrap()
        .expect("watch lock");
    assert_eq!(Tick::default().run(&watch, &now), arm(now.timestamp()));
    assert_eq!(Tick::armed(recent).run(&watch, &now), carry(recent));
    drop(guard);

    // Once the watcher lock is free, both unstamped first-sight and within-grace recover at once.
    assert_eq!(
        Tick::default().run(&watch, &now),
        watch_lost(now.timestamp()),
        "unstamped watch with recorded verdict recovers on first live sight"
    );
    assert_eq!(
        Tick::armed(recent).run(&watch, &now),
        watch_lost(now.timestamp()),
        "stamped watch within grace recovers immediately when verdict.json is recorded"
    );
    // Paused rows stay held until live.
    let paused = until(seconds_before(now.timestamp(), -60));
    assert_eq!(
        Tick::default().held(paused).run(&watch, &now),
        arm(now.timestamp())
    );
    assert_eq!(
        Tick::armed(recent).held(paused).run(&watch, &now),
        carry(recent)
    );

    // A sidecar recorded for an earlier arming must not recover on first sight or within grace.
    super::super::signal::publish_wait_verdict(&output, seconds_before(recent, 10), &recorded)
        .unwrap();
    assert_eq!(Tick::default().run(&watch, &now), arm(now.timestamp()));
    assert_eq!(Tick::armed(recent).run(&watch, &now), carry(recent));

    // Corrupt or non-shell-terminal sidecars fall back to normal grace waiting.
    for non_terminal in [
        WatchVerdict::Running { elapsed_ms: 100 },
        WatchVerdict::Lost {
            detail: "gone".to_owned(),
            elapsed_ms: 100,
        },
    ] {
        super::super::signal::publish_wait_verdict(&output, recent, &non_terminal).unwrap();
        assert_eq!(Tick::default().run(&watch, &now), arm(now.timestamp()));
        assert_eq!(Tick::armed(recent).run(&watch, &now), carry(recent));
    }
    std::fs::write(
        super::super::signal::wait_verdict_path(&output),
        b"{not json",
    )
    .unwrap();
    assert_eq!(Tick::default().run(&watch, &now), arm(now.timestamp()));
    assert_eq!(Tick::armed(recent).run(&watch, &now), carry(recent));
}

#[test]
fn lost_watch_outcome_uses_recorded_verdict_or_falls_back_to_lost() {
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let now = zdt(2026, 6, 24, 9, 5, 0);
    let armed_at = seconds_before(now.timestamp(), 300);
    let watch = loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: root.path().to_path_buf(),
        watch: Some(crate::config::WatchSpec::Command("exit 7".to_owned())),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("armer".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    });
    let output = super::super::signal::wait_output_path(&paths, NAME, watch.entry());
    std::fs::create_dir_all(output.parent().unwrap()).unwrap();
    std::fs::write(&output, "compiler failed\n").unwrap();

    for expected in [
        WatchVerdict::Exited {
            code: Some(7),
            elapsed_ms: 1_234,
        },
        WatchVerdict::Exited {
            code: None,
            elapsed_ms: 456,
        },
        WatchVerdict::TimedOut { elapsed_ms: 2_000 },
    ] {
        super::super::signal::publish_wait_verdict(&output, armed_at, &expected).unwrap();
        let outcome = lost_watch_outcome(&watch, NAME, armed_at, now.timestamp()).unwrap();
        assert_eq!(outcome.verdict, expected);
        assert_eq!(outcome.output, "compiler failed\n");
        assert_eq!(outcome.summary.bytes, 16);
        assert_eq!(outcome.summary.lines, 1);
    }

    let expected_lost = WatchVerdict::Lost {
        detail: "watcher process exited without reporting".to_owned(),
        elapsed_ms: 300_000,
    };

    // A stale sidecar from an earlier arming falls back to WatchVerdict::Lost past grace.
    super::super::signal::publish_wait_verdict(
        &output,
        seconds_before(armed_at, 10),
        &WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 50,
        },
    )
    .unwrap();
    assert_eq!(
        lost_watch_outcome(&watch, NAME, armed_at, now.timestamp())
            .unwrap()
            .verdict,
        expected_lost
    );

    super::super::signal::publish_wait_verdict(
        &output,
        armed_at,
        &WatchVerdict::Running { elapsed_ms: 100 },
    )
    .unwrap();
    assert_eq!(
        lost_watch_outcome(&watch, NAME, armed_at, now.timestamp())
            .unwrap()
            .verdict,
        expected_lost
    );

    std::fs::write(
        super::super::signal::wait_verdict_path(&output),
        b"not json",
    )
    .unwrap();
    assert_eq!(
        lost_watch_outcome(&watch, NAME, armed_at, now.timestamp())
            .unwrap()
            .verdict,
        expected_lost
    );

    super::super::signal::clear_wait_verdict(&output).unwrap();
    assert_eq!(
        lost_watch_outcome(&watch, NAME, armed_at, now.timestamp())
            .unwrap()
            .verdict,
        expected_lost
    );
}

#[test]
fn watch_recovery_paces_consecutive_ticks_and_retries_after_grace_or_rearm() {
    const WATCHED: &str = "paced-watch";
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).expect("watch runtime");
    std::fs::create_dir_all(&runtime.locks_dir).expect("runtime root");
    let t0 = zdt(2026, 6, 24, 9, 0, 0);
    let make_task = |armed_at| {
        BTreeMap::from([(
            WATCHED.to_owned(),
            LoadedTask::new(
                WATCHED,
                TaskEntry {
                    args: vec!["true".to_owned()],
                    timeout: Some("1m".to_owned()),
                    root: root.path().to_path_buf(),
                    watch: Some(crate::config::WatchSpec::Command("exit 3".to_owned())),
                    wait_meta: Some(crate::config::WaitMeta {
                        armed_at,
                        delay: None,
                        reader: Some("planner".to_owned()),
                        joined_until: None,
                    }),
                    ..TaskEntry::default()
                },
                TaskSource::Instance,
            ),
        )])
    };
    let first_armed_at = seconds_before(t0.timestamp(), 2);
    let tasks = make_task(first_armed_at);
    let output = super::super::signal::wait_output_path(&paths, WATCHED, tasks[WATCHED].entry());
    let recorded = WatchVerdict::Exited {
        code: Some(3),
        elapsed_ms: 150,
    };
    super::super::signal::publish_wait_verdict(&output, first_armed_at, &recorded).unwrap();

    let tick_at = |offset_secs: i64, tasks: BTreeMap<String, LoadedTask>| {
        let now = (t0.timestamp() + jiff::SignedDuration::from_secs(offset_secs))
            .to_zoned_datetime(jiff::tz::TimeZone::UTC);
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks,
            &now,
            LoopRunHost::Detached,
            None,
        )
    };

    assert_eq!(
        tick_at(0, tasks.clone()),
        vec![WATCHED],
        "first unstamped tick recovers immediately"
    );
    assert_eq!(
        tick_at(1, tasks.clone()),
        Vec::<String>::new(),
        "next tick 1s later is paced while recovery child runs"
    );
    assert_eq!(
        tick_at(WATCH_LOST_GRACE_SECS, tasks.clone()),
        Vec::<String>::new(),
        "still paced at the grace boundary"
    );
    assert_eq!(
        tick_at(WATCH_LOST_GRACE_SECS + 1, tasks.clone()),
        vec![WATCHED],
        "retries once past the grace if the row was never consumed"
    );
    let rearmed_at = t0.timestamp() + jiff::SignedDuration::from_secs(WATCH_LOST_GRACE_SECS + 2);
    assert_eq!(
        tick_at(WATCH_LOST_GRACE_SECS + 2, make_task(rearmed_at)),
        Vec::<String>::new(),
        "re-armed row must ignore the prior arming's verdict.json until its own verdict lands"
    );
    super::super::signal::publish_wait_verdict(&output, rearmed_at, &recorded).unwrap();
    assert_eq!(
        tick_at(WATCH_LOST_GRACE_SECS + 2, make_task(rearmed_at)),
        vec![WATCHED],
        "a newer arming with its own recorded verdict is not paced by the prior recovery"
    );
    assert_eq!(
        tick_at(WATCH_LOST_GRACE_SECS + 3, BTreeMap::new()),
        Vec::<String>::new()
    );
    let stored: BTreeMap<String, Timestamp> =
        crate::disk::atomic::read_json_cache(&watch_recovery_path(&runtime));
    assert!(
        stored.is_empty(),
        "recovery pace stamp is pruned once the row leaves the catalog"
    );
}

#[test]
fn consumed_watch_row_clears_verdict_and_skips_elder_recovery() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::consumed_watch_row_clears_verdict_and_skips_elder_recovery",
    ) {
        return;
    }
    const WATCHED: &str = "shell-consumed-race";
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(root.path(), None).unwrap();
    crate::workspace::record::write(
        &paths,
        &crate::workspace::record::WorkspaceRecord::from_resolved(&workspace),
    )
    .unwrap();
    let runtime = RuntimePaths::for_state(&paths).expect("watch runtime");
    std::fs::create_dir_all(&runtime.locks_dir).expect("runtime root");
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let armed_at = seconds_before(now.timestamp(), 2);
    let entry = TaskEntry {
        root: root.path().to_path_buf(),
        watch: Some(crate::config::WatchSpec::Command("exit 0".to_owned())),
        wait: Some(crate::config::TaskTarget {
            kind: crate::ids::AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@planner".to_owned(),
        }),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("planner".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    super::super::instances::insert(&paths, WATCHED, &entry).unwrap();
    let output = super::super::signal::wait_output_path(&paths, WATCHED, &entry);
    super::super::signal::publish_wait_verdict(
        &output,
        armed_at,
        &WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 80,
        },
    )
    .unwrap();
    assert!(super::super::signal::wait_verdict_path(&output).is_file());

    // Simulate an elder tick that loaded the catalog right before the watcher's own `loop run`
    // consumed the row and released the watch lock.
    let catalog = TaskCatalog::load_room_lenient(root.path(), &paths);
    let tasks = catalog.visible().clone();
    assert!(tasks.contains_key(WATCHED));
    assert!(
        catalog
            .consume_task(WATCHED, &tasks[WATCHED])
            .unwrap()
            .changed
    );
    assert!(
        !super::super::signal::wait_verdict_path(&output).exists(),
        "consuming a watched row must clear its verdict.json"
    );

    let fired = fire_tasks(
        &runtime,
        Some(root.path()),
        tasks,
        &now,
        LoopRunHost::Detached,
        None,
    );
    assert!(
        fired.is_empty(),
        "consumed watch row must not draw a redundant elder recovery: {fired:?}"
    );
}

#[test]
fn watch_recovery_pace_write_failure_holds_recorded_verdict_without_blocking_lost_watch() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::watch_recovery_pace_write_failure_holds_recorded_verdict_without_blocking_lost_watch",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).expect("watch runtime");
    std::fs::create_dir_all(&runtime.locks_dir).expect("runtime root");
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let recent = seconds_before(now.timestamp(), 5);
    let stale = seconds_before(now.timestamp(), WATCH_LOST_GRACE_SECS + 1);
    let make_watch = |name: &str, armed_at: Timestamp| {
        LoadedTask::new(
            name,
            TaskEntry {
                args: vec!["true".to_owned()],
                timeout: Some("1m".to_owned()),
                root: root.path().to_path_buf(),
                watch: Some(crate::config::WatchSpec::Command("exit 3".to_owned())),
                wait_meta: Some(crate::config::WaitMeta {
                    armed_at,
                    delay: None,
                    reader: Some("planner".to_owned()),
                    joined_until: None,
                }),
                ..TaskEntry::default()
            },
            TaskSource::Instance,
        )
    };
    let tasks = BTreeMap::from([
        ("lost-plain".to_owned(), make_watch("lost-plain", stale)),
        (
            "recorded-unstamped".to_owned(),
            make_watch("recorded-unstamped", recent),
        ),
        (
            "recorded-stamped".to_owned(),
            make_watch("recorded-stamped", recent),
        ),
    ]);
    for name in ["recorded-unstamped", "recorded-stamped"] {
        let output = super::super::signal::wait_output_path(&paths, name, tasks[name].entry());
        super::super::signal::publish_wait_verdict(
            &output,
            recent,
            &WatchVerdict::Exited {
                code: Some(3),
                elapsed_ms: 200,
            },
        )
        .unwrap();
    }
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([
            ("lost-plain".to_owned(), stale),
            ("recorded-stamped".to_owned(), recent),
        ]),
    )
    .unwrap();
    let pace_path = watch_recovery_path(&runtime);
    std::fs::create_dir_all(&pace_path).unwrap();

    let fired = fire_tasks(
        &runtime,
        Some(root.path()),
        tasks.clone(),
        &now,
        LoopRunHost::Detached,
        None,
    );
    assert_eq!(
        fired,
        vec!["lost-plain"],
        "ordinary past-grace lost watch must still fire when recovery pace write fails"
    );
    let stamps = last_stamps(&runtime);
    assert_eq!(stamps.get("lost-plain"), Some(&now.timestamp()));
    assert_eq!(
        stamps.get("recorded-unstamped"),
        None,
        "held unstamped recorded-verdict watch must not advance loop-fire.json"
    );
    assert_eq!(
        stamps.get("recorded-stamped"),
        Some(&recent),
        "held stamped recorded-verdict watch must keep its prior loop-fire.json stamp"
    );

    std::fs::remove_dir(&pace_path).unwrap();
    let next = (now.timestamp() + jiff::SignedDuration::from_secs(1))
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let retried = fire_tasks(
        &runtime,
        Some(root.path()),
        tasks,
        &next,
        LoopRunHost::Detached,
        None,
    );
    assert_eq!(
        retried,
        vec!["recorded-stamped", "recorded-unstamped"],
        "held recorded-verdict watches recover on the next tick once the pace cache is writable"
    );
}

/// A fired one-shot condition past the grace, still reading true, takes the
/// `fire-at` row's lost-runner test: a held run lock or a recorded attempt keeps
/// it carried, and a `start failed` row since the stamp fires it again with its
/// latch and hold start kept.
#[test]
fn stranded_once_condition_retries_only_when_its_runner_is_lost() {
    const STRANDED: &str = "stranded-once-condition";
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    std::fs::create_dir_all(&runtime.locks_dir).unwrap();
    std::fs::create_dir_all(root.path().join(".rimz/team")).unwrap();
    std::fs::write(
        root.path().join(".rimz/team/blackboard.md"),
        "Stage: Done\n",
    )
    .unwrap();
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let stamp = seconds_before(now.timestamp(), FIRE_AT_RETRY_SECS);
    let entry = TaskEntry {
        args: vec!["true".to_owned()],
        root: root.path().to_path_buf(),
        when: Some(vec!["team.stage=Done".to_owned()]),
        ..TaskEntry::default()
    };
    let task = LoadedTask::new(STRANDED, entry.clone(), TaskSource::Config);
    let id = super::super::task_record_store::mutate(|records| {
        records.mint(&task.binding(STRANDED), Timestamp::now())
    })
    .unwrap();
    let key = id.to_string();
    let latch = BTreeMap::from([(
        key.clone(),
        WhenState {
            fingerprint: Some(("team.stage=Done".to_owned(), None, entry.run_dir())),
            since: seconds_before(stamp, 60),
            fired: true,
        },
    )]);
    let tasks = BTreeMap::from([(STRANDED.to_owned(), task.clone())]);
    let pass = || {
        write_temp_then_rename_cache(
            &state_path(&runtime),
            &BTreeMap::from([(key.clone(), stamp)]),
        )
        .unwrap();
        write_temp_then_rename_cache(&when_state_path(&runtime), &latch).unwrap();
        let fired = fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        );
        assert_eq!(last_when_states(&runtime), latch, "the latch is kept");
        (fired, last_stamps(&runtime)[&key])
    };
    let record = |result| {
        let mut row = LoopRunRecord::new(STRANDED, result, LoopRunMode::Scheduled, 0);
        row.task_id = Some(id.clone());
        let _ = run_log::record_transition(&task, &row);
    };

    let lock = runtime.lock_path(super::super::run_lock::file_name(&key, None));
    let crate::disk::lease::LeaseAttempt::Acquired(held) =
        crate::disk::lease::claim(&lock, |_| Ok(())).unwrap()
    else {
        panic!("the test's run lock is free");
    };
    assert_eq!(pass(), (vec![], stamp), "a held run lock is a live runner");
    drop(held);

    record(LoopRunResult::StartFailed);
    assert_eq!(
        pass(),
        (vec![STRANDED.to_owned()], now.timestamp()),
        "a start failure since the stamp leaves the runner lost"
    );

    record(LoopRunResult::Delivered);
    assert_eq!(
        pass(),
        (vec![], stamp),
        "a recorded attempt since the stamp is not retried"
    );
}

/// A recorded attempt is read from the history once per stamp; a missing one is
/// read again, and a later stamp is a new question.
#[test]
fn a_recorded_attempt_is_remembered_per_stamp() {
    let stamp = zdt(2026, 6, 24, 9, 0, 0).timestamp();
    let key = |stamp| (PathBuf::from("/memo-root"), "memo-task".to_owned(), stamp);
    let scans = &std::cell::Cell::new(0);
    let scan = |found| {
        move || {
            scans.set(scans.get() + 1);
            found
        }
    };

    assert!(!attempt_recorded_since(key(stamp), scan(false)));
    assert!(attempt_recorded_since(key(stamp), scan(true)));
    assert!(
        attempt_recorded_since(key(stamp), scan(false)),
        "a recorded attempt never un-records, even when the history drops it"
    );
    assert_eq!(scans.get(), 2, "the remembered verdict reads no history");
    let restamped = zdt(2026, 6, 24, 9, 5, 0).timestamp();
    assert!(!attempt_recorded_since(key(restamped), scan(false)));
    assert_eq!(scans.get(), 3);
}

/// A `fire-at` row whose checkout an open fire holds is left out of the pass, stamp and all,
/// and fires on its first live sight once the record clears.
#[test]
fn a_held_fire_at_waits_unstamped_and_fires_once_cleared() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::a_held_fire_at_waits_unstamped_and_fires_once_cleared",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let stamp = seconds_before(now.timestamp(), 60);
    let tasks = one(loaded(TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: root.path().to_path_buf(),
        once_per_checkout: Some(true),
        fire_at: Some(seconds_before(stamp, 60)),
        ..TaskEntry::default()
    }));
    let ledger = super::super::task_record::path();
    crate::disk::atomic::write_temp_then_rename(
        &ledger,
        &holding(&tasks[NAME], root.path(), ScopeKind::Worktree),
    )
    .unwrap();
    write_temp_then_rename_cache(&state_path(&runtime), &one(stamp)).unwrap();
    let pass = || {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        )
    };

    assert!(
        pass().is_empty(),
        "a row whose checkout a fire holds is not dispatched"
    );
    assert!(
        !last_stamps(&runtime).contains_key(NAME),
        "and its stamp is dropped"
    );
    std::fs::remove_file(&ledger).unwrap();
    assert_eq!(
        pass(),
        vec![NAME],
        "it fires on first live sight once cleared"
    );
    assert_eq!(last_stamps(&runtime)[NAME], now.timestamp());
}

#[test]
fn a_dead_mark_fire_at_waits_unstamped_and_fires_once_settled() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::a_dead_mark_fire_at_waits_unstamped_and_fires_once_settled",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = StatePaths::for_project_root(&root).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    runtime.ensure_dirs().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&root, None).unwrap();
    crate::Store::open(paths.clone(), runtime.clone())
        .unwrap()
        .record_workspace(&workspace)
        .unwrap();
    let now = zdt(2026, 6, 24, 9, 0, 0);
    let stamp = seconds_before(now.timestamp(), 60);
    let entry = TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: root.clone(),
        once_per_checkout: Some(true),
        fire_at: Some(seconds_before(stamp, 60)),
        ..TaskEntry::default()
    };
    super::super::instances::insert(&paths, NAME, &entry).unwrap();
    let task = loaded_from(entry, super::super::catalog::TaskSource::Instance);
    let binding = task.binding(NAME);
    let task_id = super::super::task_record_store::mutate(|records| {
        let (id, record) = records.bind(&binding);
        let mut mark = super::super::test_homes::dead_mark(FireId::new(&id), false);
        mark.once = true;
        mark.opener = Some(dead_process_mark());
        record.marks.insert(root.clone(), mark);
        id
    })
    .unwrap();
    let key = task_id.to_string();
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([(key.clone(), stamp)]),
    )
    .unwrap();

    assert!(
        fire_tasks(
            &runtime,
            Some(&root),
            one(task.clone()),
            &now,
            LoopRunHost::Detached,
            None,
        )
        .is_empty()
    );
    let stamps_while_held = last_stamps(&runtime);
    assert!(
        !stamps_while_held.contains_key(&key) && !stamps_while_held.contains_key(NAME),
        "dead mark must keep holding fire-at and drop its stamp: {stamps_while_held:?}"
    );

    assert_eq!(
        super::super::run_log::settle_open_fires(&root, &mut |_, _, _| {}),
        1
    );
    let later = zdt(2026, 6, 24, 9, 10, 0);
    assert_eq!(
        fire_tasks(
            &runtime,
            Some(&root),
            one(task),
            &later,
            LoopRunHost::Detached,
            None,
        ),
        vec![NAME],
        "fire-at must fire on first live sight once its dead mark settles as errored"
    );
    assert_eq!(
        last_stamps(&runtime).get(&key).copied(),
        Some(later.timestamp())
    );
}

#[test]
fn project_task_stays_held_until_enable_and_does_not_replay() {
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 600);
    let task = loaded_from(
        TaskEntry {
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            root: PathBuf::from("/repo"),
            cron: Some("*/5 * * * *".to_owned()),
            ..TaskEntry::default()
        },
        TaskSource::Project,
    );

    assert_eq!(
        Tick::default().run(&task, &now),
        arm(now.timestamp()),
        "an unstamped disabled task still gets its first-sight stamp"
    );
    assert_eq!(
        Tick::armed(prior).run(&task, &now),
        carry(prior),
        "a project task without a local enable stays held"
    );
    let enabled = Arming {
        enabled: true,
        at: Some(now.timestamp()),
        pause_until: None,
        strikes: None,
    };
    assert_eq!(
        Tick::armed(prior).held(enabled).run(&task, &now),
        carry(prior),
        "enabling establishes a fresh replay edge"
    );
    let due = zdt(2026, 6, 24, 8, 10, 0);
    assert_eq!(
        Tick::armed(prior).held(enabled).run(&task, &due),
        fire(due.timestamp()),
        "the next occurrence fires normally"
    );
}

/// Tasks are filtered by resolved root, so a `~` root reaches its own room.
#[test]
fn workspace_filter_keeps_only_this_rooms_roots() {
    let owned = WorkspaceId::from_project_root(Path::new("/repo/owned"));
    let filtered = workspace_tasks(
        BTreeMap::from([
            ("owned".to_owned(), task("/repo/owned", "*/5 * * * *")),
            ("foreign".to_owned(), task("/repo/foreign", "*/5 * * * *")),
        ]),
        &owned,
    );
    assert_eq!(filtered.keys().cloned().collect::<Vec<_>>(), vec!["owned"]);

    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    let home = home.canonicalize().unwrap_or(home);
    let filtered = workspace_tasks(
        BTreeMap::from([("home".to_owned(), task("~", "*/5 * * * *"))]),
        &WorkspaceId::from_project_root(&home),
    );
    assert_eq!(filtered.keys().cloned().collect::<Vec<_>>(), vec!["home"]);
}

fn shell_task(name: &str, root: &Path, armed_at: Timestamp, interval: &str) -> LoadedTask {
    LoadedTask::new(
        name,
        TaskEntry {
            root: root.to_path_buf(),
            watch: Some(crate::config::WatchSpec::Command("cargo test".to_owned())),
            timeout: Some(interval.to_owned()),
            wait: Some(crate::config::TaskTarget {
                kind: crate::ids::AgentKind::new_unchecked("claude"),
                session: "sess".into(),
                handle: "@coder".to_owned(),
            }),
            wait_meta: Some(crate::config::WaitMeta {
                armed_at,
                delay: None,
                reader: Some("coder".to_owned()),
                joined_until: None,
            }),
            ..TaskEntry::default()
        },
        TaskSource::Instance,
    )
}

#[test]
fn shell_statuses_repeat_at_boundaries_collapse_downtime_and_retry_failed_starts() {
    use crate::harness::signal::{ShellProcess, ShellProcessState, ShellProcessStatus};
    use crate::proc::{ProcessSnapshot, ProcessSubtreeSample};

    let armed = Timestamp::from_second(1_700_000_000).unwrap();
    let root = Path::new("/repo");
    let tasks = BTreeMap::from([(
        "shell-a".to_owned(),
        shell_task("shell-a", root, armed, "20m"),
    )]);
    let arming = BTreeMap::new();
    let make_sample = |cpu_ticks| ProcessSubtreeSample {
        cpu_ticks,
        live_count: 3,
        all_stopped: false,
        deepest: Some(ProcessSnapshot {
            pid: 99,
            command: "cargo test".to_owned(),
        }),
    };

    // Before the first boundary: takes initial sample, sends nothing.
    let mut cache = BTreeMap::new();
    let (due, next) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        armed + jiff::SignedDuration::from_secs(30),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], make_sample(200))])),
        |_, _| Some(armed + jiff::SignedDuration::from_secs(10)),
    );
    assert!(due.is_empty());
    cache = next;

    // At boundary 1 (20m): sends first status with CPU 3s (rise from 200 baseline to 500 ticks).
    let at_20m = armed + jiff::SignedDuration::from_mins(20);
    let (due, mut next) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_20m,
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], make_sample(500))])),
        |_, _| Some(at_20m - jiff::SignedDuration::from_mins(1)),
    );
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].boundary, 1);
    assert_eq!(due[0].status.output_grew_ago_secs, Some(60));
    assert_eq!(
        due[0].status.processes,
        Some(ShellProcessStatus {
            count: 3,
            state: ShellProcessState::Running {
                cpu_secs: 3,
                idle_for_secs: None,
            },
            deepest: Some(ShellProcess {
                command: "cargo test".to_owned(),
                pid: 99,
            }),
        })
    );
    // Simulate a failed start: do NOT advance last_sent_boundary, so the next tick retries.
    cache = next.clone();
    let (retry, next_retry) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_20m + jiff::SignedDuration::from_secs(10),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], make_sample(500))])),
        |_, _| Some(at_20m - jiff::SignedDuration::from_mins(1)),
    );
    assert_eq!(retry.len(), 1, "failed start must retry on later tick");
    next = next_retry;
    // Simulate LaunchOutcome::Started advancing the sent boundary & resetting the window
    // accumulator.
    next.get_mut("shell-a").unwrap().record_sent(
        retry[0].boundary,
        at_20m + jiff::SignedDuration::from_secs(10),
    );
    cache = next;

    // Host down across boundaries 2 and 3 (at 65m): sends ONE status (boundary 3), not a burst.
    let at_65m = armed + jiff::SignedDuration::from_mins(65);
    let (due, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_65m,
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], make_sample(1_500))])),
        |_, _| Some(at_65m - jiff::SignedDuration::from_mins(2)),
    );
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].boundary, 3);
    assert_eq!(
        due[0].status.processes.as_ref().unwrap().state,
        ShellProcessState::Running {
            cpu_secs: 10,
            idle_for_secs: None,
        }
    );
}

#[test]
fn shell_statuses_pace_samples_track_stopped_and_idle_bounds_and_reset_on_rearm() {
    use crate::harness::signal::ShellProcessState;
    use crate::proc::ProcessSubtreeSample;

    let armed = Timestamp::from_second(1_700_000_000).unwrap();
    let root = Path::new("/repo");
    let tasks = BTreeMap::from([(
        "shell-a".to_owned(),
        shell_task("shell-a", root, armed, "20m"),
    )]);
    let arming = BTreeMap::new();

    // Sample 1 at +1m: sees all stopped.
    let mut sample_calls = 0usize;
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        armed + jiff::SignedDuration::from_mins(1),
        100,
        |_, _| Some(42),
        |roots| {
            sample_calls += 1;
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 0,
                    live_count: 2,
                    all_stopped: true,
                    deepest: None,
                },
            )]))
        },
        |_, _| None,
    );
    assert_eq!(sample_calls, 1);

    // Within SHELL_SAMPLE_SECS (30s later) and before boundary: does NOT sample again.
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        armed + jiff::SignedDuration::from_secs(90),
        100,
        |_, _| Some(42),
        |_| {
            sample_calls += 1;
            Some(BTreeMap::new())
        },
        |_, _| None,
    );
    assert_eq!(sample_calls, 1, "paced tick must skip proc sampling");

    // At 20m boundary, still stopped since +1m -> stopped_for_secs = 19m.
    let (due, mut cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        armed + jiff::SignedDuration::from_mins(20),
        100,
        |_, _| Some(42),
        |roots| {
            sample_calls += 1;
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 0,
                    live_count: 2,
                    all_stopped: true,
                    deepest: None,
                },
            )]))
        },
        |_, _| None,
    );
    assert_eq!(sample_calls, 2);
    assert_eq!(
        due[0].status.processes.as_ref().unwrap().state,
        ShellProcessState::AllStopped {
            stopped_for_secs: 19 * 60,
        }
    );
    cache
        .get_mut("shell-a")
        .unwrap()
        .record_sent(due[0].boundary, armed + jiff::SignedDuration::from_mins(20));

    // Resumes at +25m with output growth at +25m, then goes quiet through +60m:
    // idle_for_secs reaches back across the +40m boundary to +25m (35m idle).
    let output_at_25m = armed + jiff::SignedDuration::from_mins(25);
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        output_at_25m,
        100,
        |_, _| Some(42),
        |roots| {
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 0,
                    live_count: 2,
                    all_stopped: false,
                    deepest: None,
                },
            )]))
        },
        |_, _| Some(output_at_25m),
    );
    let (due, mut cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        armed + jiff::SignedDuration::from_mins(40),
        100,
        |_, _| Some(42),
        |roots| {
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 0,
                    live_count: 2,
                    all_stopped: false,
                    deepest: None,
                },
            )]))
        },
        |_, _| Some(output_at_25m),
    );
    assert_eq!(
        due[0].status.processes.as_ref().unwrap().state,
        ShellProcessState::Running {
            cpu_secs: 0,
            idle_for_secs: None,
        },
        "output grew within the +20m..+40m window, so not idle at +40m"
    );
    cache
        .get_mut("shell-a")
        .unwrap()
        .record_sent(due[0].boundary, armed + jiff::SignedDuration::from_mins(40));
    let (due, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        armed + jiff::SignedDuration::from_mins(60),
        100,
        |_, _| Some(42),
        |roots| {
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 0,
                    live_count: 2,
                    all_stopped: false,
                    deepest: None,
                },
            )]))
        },
        |_, _| Some(output_at_25m),
    );
    assert_eq!(
        due[0].status.processes.as_ref().unwrap().state,
        ShellProcessState::Running {
            cpu_secs: 0,
            idle_for_secs: Some(35 * 60),
        }
    );

    // Re-arming the same name with a newer armed_at resets the cache completely.
    let rearmed = armed + jiff::SignedDuration::from_mins(65);
    let rearmed_tasks = BTreeMap::from([(
        "shell-a".to_owned(),
        shell_task("shell-a", root, rearmed, "20m"),
    )]);
    let (due, next) = plan_shell_statuses(
        &rearmed_tasks,
        &arming,
        &cache,
        rearmed + jiff::SignedDuration::from_secs(10),
        100,
        |_, _| Some(99),
        |roots| {
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 0,
                    live_count: 1,
                    all_stopped: false,
                    deepest: None,
                },
            )]))
        },
        |_, _| None,
    );
    assert!(due.is_empty());
    assert_eq!(next["shell-a"].armed_at, rearmed);
    assert_eq!(next["shell-a"].stopped_since, None);
    assert_eq!(next["shell-a"].last_sent_boundary, 0);
}

#[test]
fn shell_statuses_skip_rows_without_a_live_watcher_and_degrade_without_proc() {
    use crate::proc::ProcessSubtreeSample;

    let armed = Timestamp::from_second(1_700_000_000).unwrap();
    let root = Path::new("/repo");
    let tasks = BTreeMap::from([
        (
            "shell-done".to_owned(),
            shell_task("shell-done", root, armed, "20m"),
        ),
        (
            "shell-live".to_owned(),
            shell_task("shell-live", root, armed, "20m"),
        ),
    ]);
    let arming = BTreeMap::new();
    let at_20m = armed + jiff::SignedDuration::from_mins(20);

    // Unreadable target (sample_subtrees returns None): only shell-live fires, with processes: None
    // and output growth preserved.
    let (due, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_20m,
        100,
        |name, _| (name == "shell-live").then_some(42),
        |_| None,
        |_, _| Some(at_20m - jiff::SignedDuration::from_mins(3)),
    );
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].key, "shell-live");
    assert_eq!(due[0].status.processes, None);
    assert_eq!(due[0].status.output_grew_ago_secs, Some(180));

    // Zero live command processes while watcher lives: same reduced form (processes: None).
    let (due, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_20m,
        100,
        |name, _| (name == "shell-live").then_some(42),
        |roots| {
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 0,
                    live_count: 0,
                    all_stopped: false,
                    deepest: None,
                },
            )]))
        },
        |_, _| Some(at_20m - jiff::SignedDuration::from_mins(2)),
    );
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].key, "shell-live");
    assert_eq!(due[0].status.processes, None);
    assert_eq!(due[0].status.output_grew_ago_secs, Some(120));
}

#[test]
fn shell_statuses_accumulate_rises_across_falls_avoid_zero_idle_and_treat_first_sample_as_baseline()
{
    use crate::harness::signal::ShellProcessState;
    use crate::proc::ProcessSubtreeSample;

    let armed = Timestamp::from_second(1_700_000_000).unwrap();
    let root = Path::new("/repo");
    let tasks = BTreeMap::from([(
        "shell-a".to_owned(),
        shell_task("shell-a", root, armed, "20m"),
    )]);
    let arming = BTreeMap::new();
    let sample = |cpu_ticks| ProcessSubtreeSample {
        cpu_ticks,
        live_count: 2,
        all_stopped: false,
        deepest: None,
    };

    // Case B1: total 12_300 at boundary 1, drops to 5_000 when a child exits, then rises to 8_000.
    // The rise (3_000 ticks = 30s) must report as CPU and not idle.
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        armed + jiff::SignedDuration::from_mins(1),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(2_000))])),
        |_, _| None,
    );
    let at_20m = armed + jiff::SignedDuration::from_mins(20);
    let (due_b1_1, mut cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_20m,
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    assert_eq!(
        due_b1_1[0].status.processes.as_ref().unwrap().state,
        ShellProcessState::Running {
            cpu_secs: 103,
            idle_for_secs: None,
        },
        "first window counts only rise past baseline sample"
    );
    cache
        .get_mut("shell-a")
        .unwrap()
        .record_sent(due_b1_1[0].boundary, at_20m);
    // Child exits: subtree total drops from 12_300 to 5_000.
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        armed + jiff::SignedDuration::from_mins(25),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(5_000))])),
        |_, _| None,
    );
    // Later child runs: total rises from 5_000 to 7_500, then 8_000 at 40m.
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        armed + jiff::SignedDuration::from_mins(30),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(7_500))])),
        |_, _| None,
    );
    let at_40m = armed + jiff::SignedDuration::from_mins(40);
    let (due_b1_2, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_40m,
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(8_000))])),
        |_, _| None,
    );
    assert_eq!(
        due_b1_2[0].status.processes.as_ref().unwrap().state,
        ShellProcessState::Running {
            cpu_secs: 30,
            idle_for_secs: None,
        },
        "post-fall rises must count as CPU and not idle"
    );

    // Case B2: 100 Hz, no output, baseline at +1m, 95 ticks by first status and 100 by second ->
    // idle 19m then 39m (observed since baseline), never 0s.
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        armed + jiff::SignedDuration::from_mins(1),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(0))])),
        |_, _| None,
    );
    let (due_b2_1, mut cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_20m,
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(95))])),
        |_, _| None,
    );
    assert_eq!(
        due_b2_1[0].status.processes.as_ref().unwrap().state,
        ShellProcessState::Running {
            cpu_secs: 0,
            idle_for_secs: Some(19 * 60),
        }
    );
    cache
        .get_mut("shell-a")
        .unwrap()
        .record_sent(due_b2_1[0].boundary, at_20m);
    let (due_b2_2, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_40m,
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(100))])),
        |_, _| None,
    );
    assert_eq!(
        due_b2_2[0].status.processes.as_ref().unwrap().state,
        ShellProcessState::Running {
            cpu_secs: 0,
            idle_for_secs: Some(39 * 60),
        },
        "sub-second window CPU must keep idle_for_secs anchored at the +1m baseline, never 0s"
    );

    // First-sample-is-baseline: a brand-new cache entry sampled at boundary 1 with 12_300 ticks
    // must neither attribute pre-restart CPU to the window nor claim the shell was idle.
    let (due_rebuilt, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_20m,
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    let rebuilt_procs = due_rebuilt[0].status.processes.as_ref().unwrap();
    assert_eq!(rebuilt_procs.count, 2);
    assert_eq!(
        rebuilt_procs.state,
        ShellProcessState::RunningUnmeasured,
        "first sample of a rebuilt entry sets baseline without claiming CPU or idle"
    );
}

#[test]
fn shell_statuses_omit_unmeasured_cpu_and_anchor_idle_at_first_baseline() {
    use crate::harness::signal::ShellProcessState;
    use crate::proc::ProcessSubtreeSample;

    let armed = Timestamp::from_second(1_700_000_000).unwrap();
    let root = Path::new("/repo");
    let tasks = BTreeMap::from([(
        "shell-a".to_owned(),
        shell_task("shell-a", root, armed, "20m"),
    )]);
    let arming = BTreeMap::new();
    let sample = |cpu_ticks| ProcessSubtreeSample {
        cpu_ticks,
        live_count: 2,
        all_stopped: false,
        deepest: None,
    };
    let at_mins = |m| armed + jiff::SignedDuration::from_mins(m);
    let state_of = |due: &[DueShellStatus]| due[0].status.processes.as_ref().unwrap().state.clone();

    let mut actual = Vec::new();

    // 1. First sample on due tick WITH output growth in window: omit CPU claim, keep output age.
    let (due, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(20),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| Some(at_mins(19)),
    );
    assert_eq!(due[0].status.output_grew_ago_secs, Some(60));
    actual.push(("first_due_with_output_growth", state_of(&due)));

    // 2. Earlier unreadable samples (last_sample_at = Some, last_cpu_ticks = None) then due sample.
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(1),
        100,
        |_, _| Some(42),
        |_| None,
        |_, _| Some(at_mins(1)),
    );
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_mins(2),
        100,
        |_, _| Some(42),
        |_| Some(BTreeMap::new()),
        |_, _| Some(at_mins(1)),
    );
    let (due, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_mins(20),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| Some(at_mins(1)),
    );
    actual.push(("after_earlier_none_samples", state_of(&due)));

    // 3. Prior boundary sent degraded (sample = None), then first usable sample on boundary 2.
    let (due_b1, mut cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(20),
        100,
        |_, _| Some(42),
        |_| None,
        |_, _| None,
    );
    assert_eq!(due_b1[0].status.processes, None);
    cache
        .get_mut("shell-a")
        .unwrap()
        .record_sent(due_b1[0].boundary, at_mins(20));
    let (due_b2, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_mins(40),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    actual.push(("after_degraded_boundary", state_of(&due_b2)));

    // 4. Late baseline at +19m (not due) -> boundary 1 at +20m reports 1m idle, not 20m.
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(19),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    let (due, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_mins(20),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    actual.push(("late_baseline_19m_to_20m", state_of(&due)));

    // 5. Late baseline at +59m (boundary 2 unmeasured) -> boundary 3 at +60m reports 1m idle, not
    //    1h.
    let (due_59, mut cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(59),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(300_000))])),
        |_, _| None,
    );
    actual.push(("late_baseline_59m_due", state_of(&due_59)));
    cache
        .get_mut("shell-a")
        .unwrap()
        .record_sent(due_59[0].boundary, at_mins(59));
    let (due_60, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_mins(60),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(300_000))])),
        |_, _| None,
    );
    actual.push(("late_baseline_59m_to_60m", state_of(&due_60)));

    // 6. Late baseline at +19m after earlier output at +5m -> boundary 2 at +40m reports 21m, not
    //    35m.
    let (_, cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(19),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| Some(at_mins(5)),
    );
    let (due_20, mut cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_mins(20),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| Some(at_mins(5)),
    );
    cache
        .get_mut("shell-a")
        .unwrap()
        .record_sent(due_20[0].boundary, at_mins(20));
    let (due_40, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        at_mins(40),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| Some(at_mins(5)),
    );
    actual.push(("late_baseline_after_earlier_output", state_of(&due_40)));

    // 7. Failed spawn retry after first-sample due tick at +20m (record_sent NOT called).
    let (due_first, failed_cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(20),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    actual.push(("failed_spawn_first", state_of(&due_first)));
    let (due_same_sec, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &failed_cache,
        at_mins(20),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    actual.push(("retry_same_second", state_of(&due_same_sec)));
    let (due_sub_sec, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &failed_cache,
        at_mins(20) + jiff::SignedDuration::from_millis(500),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    actual.push(("retry_sub_second", state_of(&due_sub_sec)));
    let (_, later_failed_cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(20) + jiff::SignedDuration::from_secs(10),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    let (due_clock_back, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &later_failed_cache,
        at_mins(20) + jiff::SignedDuration::from_secs(5),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    actual.push(("retry_clock_step_back", state_of(&due_clock_back)));
    let (due_10s_quiet, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &failed_cache,
        at_mins(20) + jiff::SignedDuration::from_secs(10),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_300))])),
        |_, _| None,
    );
    actual.push(("retry_10s_quiet", state_of(&due_10s_quiet)));
    let (due_10s_busy, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &failed_cache,
        at_mins(20) + jiff::SignedDuration::from_secs(10),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample(12_500))])),
        |_, _| None,
    );
    actual.push(("retry_10s_busy", state_of(&due_10s_busy)));

    // 8. First sample all-stopped on due tick still reports AllStopped { stopped_for_secs: 0 }.
    let (due_stopped, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_mins(20),
        100,
        |_, _| Some(42),
        |roots| {
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 12_300,
                    live_count: 2,
                    all_stopped: true,
                    deepest: None,
                },
            )]))
        },
        |_, _| None,
    );
    actual.push(("first_due_all_stopped", state_of(&due_stopped)));

    let expected = vec![
        (
            "first_due_with_output_growth",
            ShellProcessState::RunningUnmeasured,
        ),
        (
            "after_earlier_none_samples",
            ShellProcessState::RunningUnmeasured,
        ),
        (
            "after_degraded_boundary",
            ShellProcessState::RunningUnmeasured,
        ),
        (
            "late_baseline_19m_to_20m",
            ShellProcessState::Running {
                cpu_secs: 0,
                idle_for_secs: Some(60),
            },
        ),
        (
            "late_baseline_59m_due",
            ShellProcessState::RunningUnmeasured,
        ),
        (
            "late_baseline_59m_to_60m",
            ShellProcessState::Running {
                cpu_secs: 0,
                idle_for_secs: Some(60),
            },
        ),
        (
            "late_baseline_after_earlier_output",
            ShellProcessState::Running {
                cpu_secs: 0,
                idle_for_secs: Some(21 * 60),
            },
        ),
        ("failed_spawn_first", ShellProcessState::RunningUnmeasured),
        ("retry_same_second", ShellProcessState::RunningUnmeasured),
        ("retry_sub_second", ShellProcessState::RunningUnmeasured),
        (
            "retry_clock_step_back",
            ShellProcessState::RunningUnmeasured,
        ),
        (
            "retry_10s_quiet",
            ShellProcessState::Running {
                cpu_secs: 0,
                idle_for_secs: Some(10),
            },
        ),
        (
            "retry_10s_busy",
            ShellProcessState::Running {
                cpu_secs: 2,
                idle_for_secs: None,
            },
        ),
        (
            "first_due_all_stopped",
            ShellProcessState::AllStopped {
                stopped_for_secs: 0,
            },
        ),
    ];
    assert_eq!(actual, expected);
}

#[test]
fn shell_statuses_preserve_cache_across_transient_watcher_probe_miss() {
    use crate::proc::ProcessSubtreeSample;

    let armed = Timestamp::from_second(1_700_000_000).unwrap();
    let root = Path::new("/repo");
    let tasks = BTreeMap::from([(
        "shell-a".to_owned(),
        shell_task("shell-a", root, armed, "20m"),
    )]);
    let arming = BTreeMap::new();
    let sample = ProcessSubtreeSample {
        cpu_ticks: 100,
        live_count: 1,
        all_stopped: false,
        deepest: None,
    };

    let at_20m = armed + jiff::SignedDuration::from_mins(20);
    let (due, mut cache) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_20m,
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample.clone())])),
        |_, _| None,
    );
    assert_eq!(due.len(), 1);
    cache
        .get_mut("shell-a")
        .unwrap()
        .record_sent(due[0].boundary, at_20m);

    // Transient watcher probe failure yields None: existing cache entry must stay intact.
    let (due_miss, cache_after_miss) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache,
        armed + jiff::SignedDuration::from_mins(25),
        100,
        |_, _| None,
        |_| Some(BTreeMap::new()),
        |_, _| None,
    );
    assert!(due_miss.is_empty());
    assert_eq!(
        cache_after_miss
            .get("shell-a")
            .map(|c| c.last_sent_boundary),
        Some(1),
        "transient probe miss must preserve existing cache entry"
    );

    // Next healthy tick before boundary 2 must not re-send boundary 1.
    let (due_recovered, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &cache_after_miss,
        armed + jiff::SignedDuration::from_mins(26),
        100,
        |_, _| Some(42),
        |roots| Some(BTreeMap::from([(roots[0], sample)])),
        |_, _| None,
    );
    assert!(
        due_recovered.is_empty(),
        "recovered probe must not re-send already-sent boundary 1: {due_recovered:?}"
    );
}

#[test]
fn shell_statuses_bound_oversized_deepest_command_before_signal_json() {
    use crate::proc::{ProcessSnapshot, ProcessSubtreeSample};

    let armed = Timestamp::from_second(1_700_000_000).unwrap();
    let root = Path::new("/repo");
    let tasks = BTreeMap::from([(
        "shell-a".to_owned(),
        shell_task("shell-a", root, armed, "20m"),
    )]);
    let arming = BTreeMap::new();
    let huge = format!("ld {}\n{}", "a".repeat(100_000), "b".repeat(100_000));
    let at_20m = armed + jiff::SignedDuration::from_mins(20);
    let (due, _) = plan_shell_statuses(
        &tasks,
        &arming,
        &BTreeMap::new(),
        at_20m,
        100,
        |_, _| Some(42),
        |roots| {
            Some(BTreeMap::from([(
                roots[0],
                ProcessSubtreeSample {
                    cpu_ticks: 0,
                    live_count: 1,
                    all_stopped: false,
                    deepest: Some(ProcessSnapshot {
                        pid: 777,
                        command: huge.clone(),
                    }),
                },
            )]))
        },
        |_, _| None,
    );
    let bounded = &due[0]
        .status
        .processes
        .as_ref()
        .unwrap()
        .deepest
        .as_ref()
        .unwrap()
        .command;
    let huge_one_line = crate::harness::signal::one_line(&huge);
    let expected = crate::theme::fmt::command_preview(&huge_one_line);
    assert_eq!(bounded, expected.as_ref());
    assert!(
        bounded.chars().count() <= 120,
        "bounded len: {}",
        bounded.len()
    );
    assert!(!bounded.contains(['\n', '\r']), "{bounded:?}");
    let bounded_one_line = crate::harness::signal::one_line(bounded);
    let rendered_again = crate::theme::fmt::command_preview(&bounded_one_line);
    assert_eq!(
        rendered_again.as_ref(),
        bounded.as_str(),
        "host-side bounding must be idempotent with renderer preview"
    );
}

fn write_stage_board(dir: &Path, stage: &str) {
    let board = dir.join(".rimz/team/blackboard.md");
    std::fs::create_dir_all(board.parent().unwrap()).unwrap();
    std::fs::write(board, format!("Stage: {stage}\n")).unwrap();
}

fn repeating_stage_task(root: &Path, when: &str, hold: Option<&str>) -> LoadedTask {
    loaded(TaskEntry {
        root: root.to_path_buf(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        when: Some(vec![when.to_owned()]),
        hold: hold.map(str::to_owned),
        repeat: true,
        ..TaskEntry::default()
    })
}

fn delete_runtime_lanes(runtime: &RuntimePaths) {
    for path in [state_path(runtime), when_state_path(runtime)] {
        if path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
    }
}

#[test]
fn durable_latch_blocks_refire_after_lanes_deleted_and_rearms_on_false() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_blocks_refire_after_lanes_deleted_and_rearms_on_false",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let task = repeating_stage_task(root.path(), "team.stage=Done", None);
    let tasks = one(task.clone());
    let tick = |minute: i8| {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &zdt(2026, 6, 24, 8, minute, 0),
            LoopRunHost::Detached,
            None,
        )
    };

    assert!(tick(0).is_empty(), "first sight arms without firing");
    assert_eq!(tick(1), vec![NAME], "second tick fires once");
    let records = task_record::load().unwrap();
    let (_, record) = records
        .live(&task.key(NAME))
        .expect("fire binds a durable task record");
    assert_eq!(
        record.condition_latches.get(""),
        Some(&task_record::ConditionLatch {
            when: "team.stage=Done".to_owned(),
            hold: None,
            run_dir: task.entry().run_dir(),
        }),
        "durable latch persisted under empty checkout key: {:?}",
        record.condition_latches
    );

    delete_runtime_lanes(&runtime);
    assert!(
        tick(2).is_empty(),
        "first tick after reboot re-arms without firing"
    );
    assert!(
        tick(3).is_empty(),
        "second tick after reboot stays latched without refiring"
    );
    assert!(
        tick(4).is_empty(),
        "steady tick after reboot stays latched without refiring"
    );

    write_stage_board(root.path(), "Review");
    assert!(tick(5).is_empty(), "false reading does not fire");
    let cleared = task_record::load().unwrap();
    assert!(
        cleared
            .live(&task.key(NAME))
            .unwrap()
            .1
            .condition_latches
            .is_empty(),
        "false reading clears the durable latch"
    );

    write_stage_board(root.path(), "Done");
    assert_eq!(
        tick(6),
        vec![NAME],
        "true reading after false fires once more"
    );
}

#[test]
fn durable_latch_claim_under_lock_drops_racing_fire_and_keeps_concurrent_writes() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_claim_under_lock_drops_racing_fire_and_keeps_concurrent_writes",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let task = repeating_stage_task(root.path(), "team.stage=Done", None);
    let tasks = one(task.clone());
    let now = zdt(2026, 6, 24, 8, 5, 0);
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &one(seconds_before(now.timestamp(), 60)),
    )
    .unwrap();

    let lock_path = crate::disk::paths::loops_dir().join("tasks.lock");
    let when_path = when_state_path(&runtime);
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_bg = std::sync::Arc::clone(&done);
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let binding = task.binding(NAME);
    let other_binding = task_record::Binding {
        scope: task_record::Scope::Machine,
        name: "concurrent-sibling".to_owned(),
    };
    let expected_latch = task_record::ConditionLatch {
        when: "team.stage=Done".to_owned(),
        hold: None,
        run_dir: task.entry().run_dir(),
    };
    let latch_bg = expected_latch.clone();
    let other_bg = other_binding.clone();
    let racer = std::thread::spawn(move || {
        let guard = crate::disk::lock::WorkspaceLock::acquire(&lock_path).unwrap();
        locked_tx.send(()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !when_path.exists()
            && !done_bg.load(std::sync::atomic::Ordering::Acquire)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Simulate a winning concurrent tick writing both this task's latch and another task's
        // state before releasing `tasks.lock`.
        let mut records = task_record::load_from(&task_record::path()).unwrap();
        let (_, record) = records.bind(&binding);
        record.condition_latches.insert(String::new(), latch_bg);
        records.bind(&other_bg);
        crate::disk::atomic::write_temp_then_rename(&task_record::path(), &records).unwrap();
        drop(guard);
    });
    locked_rx.recv().unwrap();

    let fired = fire_tasks(
        &runtime,
        Some(root.path()),
        tasks,
        &now,
        LoopRunHost::Detached,
        None,
    );
    done.store(true, std::sync::atomic::Ordering::Release);
    racer.join().unwrap();

    assert!(
        fired.is_empty(),
        "claim under tasks.lock must drop a fire whose latch is already set: {fired:?}"
    );
    let records = task_record::load().unwrap();
    assert!(
        records.live(&other_binding.key()).is_some(),
        "planner must not overwrite concurrent task_record updates with a pre-lock snapshot"
    );
    assert_eq!(
        records
            .live(&task.key(NAME))
            .unwrap()
            .1
            .condition_latches
            .get(""),
        Some(&expected_latch)
    );
}

#[test]
fn durable_latch_write_failure_suppresses_condition_fire_and_preserves_clock_fires() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_write_failure_suppresses_condition_fire_and_preserves_clock_fires",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([("clock".to_owned(), prior), ("condition".to_owned(), prior)]),
    )
    .unwrap();
    let base = TaskEntry {
        root: root.path().to_owned(),
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        ..TaskEntry::default()
    };
    let tasks = BTreeMap::from([
        (
            "clock".to_owned(),
            loaded(TaskEntry {
                cron: Some("5 8 * * *".to_owned()),
                ..base.clone()
            }),
        ),
        (
            "condition".to_owned(),
            loaded(TaskEntry {
                when: Some(vec!["team.stage=Done".to_owned()]),
                repeat: true,
                ..base
            }),
        ),
    ]);
    // Put a directory at `tasks.lock` so `task_record::load()` still succeeds (missing file) while
    // `task_record_store::mutate` fails with EISDIR for every uid including root.
    let lock_path = crate::disk::paths::loops_dir().join("tasks.lock");
    std::fs::create_dir_all(&lock_path).unwrap();

    assert_eq!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        ),
        vec!["clock"],
        "failed latch write suppresses only the condition fire"
    );
    assert!(
        last_when_states(&runtime)
            .get("condition")
            .is_none_or(|state| !state.fired),
        "runtime cache must not stay fired=true after a failed latch write: {:?}",
        last_when_states(&runtime)
    );

    std::fs::remove_dir(&lock_path).unwrap();
    assert_eq!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks,
            &now,
            LoopRunHost::Detached,
            None,
        ),
        vec!["condition"],
        "condition fires once the task record lock is writable again"
    );
}

#[test]
fn durable_latch_rules_for_unknown_not_live_and_changed_fingerprint() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_rules_for_unknown_not_live_and_changed_fingerprint",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    write_stage_board(other_dir.path(), "Done");
    let task = repeating_stage_task(root.path(), "team.stage=Done", None);
    let tick = |task: &LoadedTask, minute: i8| {
        fire_tasks(
            &runtime,
            Some(root.path()),
            one(task.clone()),
            &zdt(2026, 6, 24, 8, minute, 0),
            LoopRunHost::Detached,
            None,
        )
    };
    assert!(tick(&task, 0).is_empty());
    assert_eq!(tick(&task, 1), vec![NAME]);
    let initial_latch = task_record::load()
        .unwrap()
        .live(&task.key(NAME))
        .unwrap()
        .1
        .condition_latches
        .get("")
        .cloned()
        .expect("latch written on fire");

    // Not-Live (paused) carries the durable latch unchanged even when the board turns false.
    write_stage_board(root.path(), "Review");
    super::super::task_record_store::mutate(|records| {
        let record = records.live_mut(&task.key(NAME)).unwrap();
        record.arming = Some(until(zdt(2026, 6, 24, 9, 0, 0).timestamp()));
    })
    .unwrap();
    assert!(tick(&task, 2).is_empty());
    assert_eq!(
        task_record::load()
            .unwrap()
            .live(&task.key(NAME))
            .unwrap()
            .1
            .condition_latches
            .get(""),
        Some(&initial_latch),
        "not-Live task must carry durable latch unchanged"
    );

    // Re-enable and evaluate an unknown reading (missing board -> unknown): carries unchanged.
    super::super::task_record_store::mutate(|records| {
        let record = records.live_mut(&task.key(NAME)).unwrap();
        record.arming = None;
    })
    .unwrap();
    std::fs::remove_file(root.path().join(".rimz/team/blackboard.md")).unwrap();
    assert!(tick(&task, 3).is_empty());
    assert_eq!(
        task_record::load()
            .unwrap()
            .live(&task.key(NAME))
            .unwrap()
            .1
            .condition_latches
            .get(""),
        Some(&initial_latch),
        "unknown reading must carry durable latch unchanged"
    );

    // Restore board to Done; changed expression, hold, or dir does not count as fired.
    write_stage_board(root.path(), "Done");
    let changed_expr = repeating_stage_task(root.path(), "!team.stage=Review", None);
    assert_eq!(
        tick(&changed_expr, 4),
        vec![NAME],
        "edited when expression does not match prior latch"
    );
    let changed_hold = repeating_stage_task(root.path(), "!team.stage=Review", Some("5m"));
    assert!(
        tick(&changed_hold, 5).is_empty(),
        "edited hold starts a new hold period instead of counting as fired"
    );
    assert_eq!(
        tick(&changed_hold, 10),
        vec![NAME],
        "edited hold fires once the new hold elapses"
    );
    let mut dir_entry = changed_hold.entry().clone();
    dir_entry.dir = Some(other_dir.path().to_path_buf());
    dir_entry.hold = None;
    let changed_dir = loaded(dir_entry);
    assert_eq!(
        tick(&changed_dir, 11),
        vec![NAME],
        "edited run_dir does not match prior latch"
    );
}

#[test]
fn durable_latch_upgrade_persists_cache_only_fired_state_without_refiring() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_upgrade_persists_cache_only_fired_state_without_refiring",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let task = repeating_stage_task(root.path(), "team.stage=Done", None);
    let tasks = one(task.clone());
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    write_temp_then_rename_cache(&state_path(&runtime), &one(prior)).unwrap();
    write_temp_then_rename_cache(
        &when_state_path(&runtime),
        &one(WhenState {
            fingerprint: Some(("team.stage=Done".to_owned(), None, task.entry().run_dir())),
            since: prior,
            fired: true,
        }),
    )
    .unwrap();
    assert!(
        !task_record::path().exists(),
        "precondition: no durable record before upgrade tick"
    );

    let fired = fire_tasks(
        &runtime,
        Some(root.path()),
        tasks.clone(),
        &now,
        LoopRunHost::Detached,
        None,
    );
    assert!(
        fired.is_empty(),
        "upgrade tick must not fire an already cache-latched condition: {fired:?}"
    );
    let records = task_record::load().unwrap();
    assert_eq!(
        records
            .live(&task.key(NAME))
            .expect("upgrade tick binds record")
            .1
            .condition_latches
            .get(""),
        Some(&task_record::ConditionLatch {
            when: "team.stage=Done".to_owned(),
            hold: None,
            run_dir: task.entry().run_dir(),
        }),
        "upgrade tick persists durable latch"
    );

    // Deleting runtime lanes afterward must still prevent refiring.
    delete_runtime_lanes(&runtime);
    assert!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &zdt(2026, 6, 24, 8, 6, 0),
            LoopRunHost::Detached,
            None,
        )
        .is_empty()
    );
    assert!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks,
            &zdt(2026, 6, 24, 8, 7, 0),
            LoopRunHost::Detached,
            None,
        )
        .is_empty()
    );
}

#[test]
fn durable_latch_steady_ticks_do_not_write_tasks_json() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_steady_ticks_do_not_write_tasks_json",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let task = repeating_stage_task(root.path(), "team.stage=Done", Some("5m"));
    let tasks = one(task);
    let tick = |minute: i8| {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &zdt(2026, 6, 24, 8, minute, 0),
            LoopRunHost::Detached,
            None,
        )
    };

    // Arming and holding ticks do not create or write tasks.json.
    assert!(tick(0).is_empty());
    assert!(!task_record::path().exists(), "arming writes no tasks.json");
    assert!(tick(1).is_empty());
    assert!(tick(2).is_empty());
    assert!(
        !task_record::path().exists(),
        "steady holding ticks write no tasks.json"
    );

    // Firing at the hold boundary writes tasks.json once.
    let before_fire_fsyncs = crate::disk::atomic::testkit::fsync_count();
    assert_eq!(tick(6), vec![NAME]);
    assert!(
        crate::disk::atomic::testkit::fsync_count() > before_fire_fsyncs,
        "fire transition writes tasks.json"
    );
    let bytes_after_fire = std::fs::read(task_record::path()).unwrap();

    // Steady true ticks (including after runtime key moves name -> id) do not write tasks.json.
    let fsyncs_steady = crate::disk::atomic::testkit::fsync_count();
    for minute in [7, 8, 9] {
        assert!(tick(minute).is_empty(), "minute {minute}");
    }
    assert_eq!(
        crate::disk::atomic::testkit::fsync_count(),
        fsyncs_steady,
        "steady true ticks must not write tasks.json"
    );
    assert_eq!(
        std::fs::read(task_record::path()).unwrap(),
        bytes_after_fire
    );

    // False transition writes tasks.json once; subsequent steady false ticks write nothing.
    write_stage_board(root.path(), "Review");
    let before_clear_fsyncs = crate::disk::atomic::testkit::fsync_count();
    assert!(tick(10).is_empty());
    assert!(
        crate::disk::atomic::testkit::fsync_count() > before_clear_fsyncs,
        "false clear transition writes tasks.json"
    );
    let bytes_after_clear = std::fs::read(task_record::path()).unwrap();
    let fsyncs_false_steady = crate::disk::atomic::testkit::fsync_count();
    for minute in [11, 12] {
        assert!(tick(minute).is_empty(), "minute {minute}");
    }
    assert_eq!(
        crate::disk::atomic::testkit::fsync_count(),
        fsyncs_false_steady,
        "steady false ticks must not write tasks.json"
    );
    assert_eq!(
        std::fs::read(task_record::path()).unwrap(),
        bytes_after_clear
    );
}

#[test]
fn durable_latch_hold_clock_restarts_after_lanes_deleted_without_double_firing() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_hold_clock_restarts_after_lanes_deleted_without_double_firing",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let tasks = one(repeating_stage_task(
        root.path(),
        "team.stage=Done",
        Some("30m"),
    ));
    let tick = |hour: i8, minute: i8, second: i8| {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &zdt(2026, 6, 24, hour, minute, second),
            LoopRunHost::Detached,
            None,
        )
    };

    // Arm at 08:00, begin holding at 08:01.
    assert!(tick(8, 0, 0).is_empty());
    assert!(tick(8, 1, 0).is_empty());
    assert!(tick(8, 20, 0).is_empty());

    // Reboot before the hold completes: the hold clock restarts and fires later, not early.
    delete_runtime_lanes(&runtime);
    assert!(tick(8, 21, 0).is_empty(), "re-arms");
    assert!(tick(8, 22, 0).is_empty(), "restarts 30m hold at 08:22");
    assert!(
        tick(8, 31, 0).is_empty(),
        "original 08:31 boundary does not fire after hold restarted"
    );
    assert!(tick(8, 51, 59).is_empty(), "one second before new boundary");
    assert_eq!(tick(8, 52, 0), vec![NAME], "fires at new 30m boundary");

    // Reboot after firing: never fires a second time even well past 30m.
    delete_runtime_lanes(&runtime);
    assert!(tick(8, 53, 0).is_empty());
    assert!(tick(8, 54, 0).is_empty());
    assert!(tick(9, 30, 0).is_empty());
}

#[test]
fn durable_latch_fresh_bind_moves_runtime_key_from_name_to_id_without_double_fire() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_fresh_bind_moves_runtime_key_from_name_to_id_without_double_fire",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let task = repeating_stage_task(root.path(), "team.stage=Done", None);
    let tasks = one(task.clone());
    let tick = |minute: i8| {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &zdt(2026, 6, 24, 8, minute, 0),
            LoopRunHost::Detached,
            None,
        )
    };

    assert!(tick(0).is_empty());
    assert!(last_stamps(&runtime).contains_key(NAME));
    assert!(!task_record::path().exists());

    assert_eq!(tick(1), vec![NAME]);
    let id = task_record::load()
        .unwrap()
        .live(&task.key(NAME))
        .expect("fire binds a fresh record")
        .0
        .to_string();

    // Next tick transitions runtime keys from NAME to TaskId without losing the latch or firing.
    assert!(tick(2).is_empty(), "key move must not cause a second fire");
    let stamps = last_stamps(&runtime);
    let states = last_when_states(&runtime);
    assert!(
        stamps.contains_key(&id) && !stamps.contains_key(NAME),
        "fire stamp moved from name to id: {stamps:?}"
    );
    assert!(
        states.get(&id).is_some_and(|state| state.fired) && !states.contains_key(NAME),
        "when state moved from name to id with fired=true: {states:?}"
    );
    assert!(
        task_record::load()
            .unwrap()
            .live(&task.key(NAME))
            .unwrap()
            .1
            .condition_latches
            .contains_key(""),
        "durable latch kept across key move"
    );
}

#[test]
fn durable_latch_each_worktree_scopes_per_checkout_and_drops_gone_checkout() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_each_worktree_scopes_per_checkout_and_drops_gone_checkout",
    ) {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "--allow-empty", "-qm", "initial"]);

    let alpha = crate::worktree::create(
        &repo,
        &crate::config::WorktreeConfig::default(),
        Some("alpha"),
        None,
        None,
        false,
        crate::worktree::LaunchBase::Configured,
    )
    .unwrap()
    .marker
    .worktree_path;
    let beta = crate::worktree::create(
        &repo,
        &crate::config::WorktreeConfig::default(),
        Some("beta"),
        None,
        None,
        false,
        crate::worktree::LaunchBase::Configured,
    )
    .unwrap()
    .marker
    .worktree_path;
    let alpha_key = crate::utils::path::normalize_path_lexical(&alpha)
        .display()
        .to_string();
    let beta_key = crate::utils::path::normalize_path_lexical(&beta)
        .display()
        .to_string();

    write_stage_board(&alpha, "Done");
    write_stage_board(&beta, "Review");
    let runtime = RuntimePaths::under(WorkspaceId::from_project_root(&repo), &repo).unwrap();
    runtime.ensure_dirs().unwrap();
    let task = LoadedTask::new(
        "fanout",
        TaskEntry {
            root: repo.clone(),
            args: vec!["true".to_owned()],
            timeout: Some("1m".to_owned()),
            when: Some(vec!["team.stage=Done".to_owned()]),
            repeat: true,
            each_worktree: true,
            ..TaskEntry::default()
        },
        TaskSource::Config,
    );
    let tasks = BTreeMap::from([("fanout".to_owned(), task.clone())]);
    let tick = |minute: i8| {
        fire_tasks(
            &runtime,
            Some(&repo),
            tasks.clone(),
            &zdt(2026, 6, 24, 8, minute, 0),
            LoopRunHost::Detached,
            None,
        )
    };

    assert!(tick(0).is_empty(), "arms both checkouts");
    assert_eq!(tick(1), vec!["fanout"], "fires alpha only");
    let latches = task_record::load()
        .unwrap()
        .live(&task.key("fanout"))
        .unwrap()
        .1
        .condition_latches
        .clone();
    assert_eq!(
        latches.keys().cloned().collect::<Vec<_>>(),
        vec![alpha_key.clone()],
        "only alpha is latched: {latches:?}"
    );
    assert_eq!(
        latches[&alpha_key].run_dir,
        task.entry().run_dir(),
        "checkout stays outside the fingerprint"
    );

    // Delete lanes and flip beta to Done: alpha stays latched while beta fires.
    delete_runtime_lanes(&runtime);
    write_stage_board(&beta, "Done");
    assert!(tick(2).is_empty(), "re-arms both");
    assert_eq!(tick(3), vec!["fanout"], "fires beta only, not alpha");
    let latches = task_record::load()
        .unwrap()
        .live(&task.key("fanout"))
        .unwrap()
        .1
        .condition_latches
        .clone();
    assert!(latches.contains_key(&alpha_key) && latches.contains_key(&beta_key));

    // Remove alpha's directory: the next live tick drops alpha's stale latch and keeps beta's.
    std::fs::remove_dir_all(&alpha).unwrap();
    assert!(tick(4).is_empty());
    let latches = task_record::load()
        .unwrap()
        .live(&task.key("fanout"))
        .unwrap()
        .1
        .condition_latches
        .clone();
    assert_eq!(
        latches.keys().cloned().collect::<Vec<_>>(),
        vec![beta_key],
        "gone checkout latch dropped on live tick: {latches:?}"
    );
}

#[test]
fn durable_latch_edit_then_revert_fires_instead_of_reviving_old_latch() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_edit_then_revert_fires_instead_of_reviving_old_latch",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let no_hold = repeating_stage_task(root.path(), "team.stage=Done", None);
    let with_hold = repeating_stage_task(root.path(), "team.stage=Done", Some("1h"));
    let tick = |task: &LoadedTask, minute: i8| {
        fire_tasks(
            &runtime,
            Some(root.path()),
            one(task.clone()),
            &zdt(2026, 6, 24, 8, minute, 0),
            LoopRunHost::Detached,
            None,
        )
    };

    assert!(tick(&no_hold, 0).is_empty(), "arms on first sight");
    assert_eq!(tick(&no_hold, 1), vec![NAME], "fires under fp0");
    assert!(
        task_record::load()
            .unwrap()
            .live(&no_hold.key(NAME))
            .unwrap()
            .1
            .condition_latches
            .contains_key(""),
        "fp0 latch persisted"
    );

    // Edit in `for = "1h"` (fp1): starts a fresh hold period and clears the stale fp0 latch.
    assert!(
        tick(&with_hold, 2).is_empty(),
        "hold has not elapsed under fp1"
    );
    assert!(
        task_record::load()
            .unwrap()
            .live(&with_hold.key(NAME))
            .unwrap()
            .1
            .condition_latches
            .is_empty(),
        "stale fp0 latch must be cleared when a live true tick evaluates under fp1: {:?}",
        task_record::load()
            .unwrap()
            .live(&with_hold.key(NAME))
            .unwrap()
            .1
            .condition_latches
    );

    // Revert `for` before the hour elapses (back to fp0): must fire, not revive the old fp0 latch.
    assert_eq!(
        tick(&no_hold, 3),
        vec![NAME],
        "reverting to fp0 before fp1 matures must fire instead of reviving the old durable latch"
    );
}

#[test]
fn durable_latch_cache_and_latch_write_failures_keep_clear_in_sync() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_cache_and_latch_write_failures_keep_clear_in_sync",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    write_stage_board(other_dir.path(), "Done");

    let mut clearing_entry = repeating_stage_task(root.path(), "team.stage=Done", None)
        .entry()
        .clone();
    clearing_entry.dir = Some(other_dir.path().to_path_buf());
    let clearing = LoadedTask::new("clearing", clearing_entry, TaskSource::Config);
    let holding = LoadedTask::new(
        "holding",
        repeating_stage_task(root.path(), "team.stage=Done", Some("5m"))
            .entry()
            .clone(),
        TaskSource::Config,
    );
    let tasks = BTreeMap::from([
        ("clearing".to_owned(), clearing.clone()),
        ("holding".to_owned(), holding.clone()),
    ]);
    let tick = |minute: i8| {
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &zdt(2026, 6, 24, 8, minute, 0),
            LoopRunHost::Detached,
            None,
        )
    };

    assert!(tick(0).is_empty(), "arms both tasks");
    assert_eq!(tick(1), vec!["clearing"], "clearing fires; holding starts");
    let clearing_id = task_record::load()
        .unwrap()
        .live(&clearing.key("clearing"))
        .expect("clearing bound on fire")
        .0
        .to_string();
    // Next tick rekeys clearing from name to TaskId so cache and record share one key.
    assert!(tick(2).is_empty());

    // Direction 1: cache write fails on a false tick for `clearing` while `holding` changes
    // `next_when` (EISDIR on `loop-when.json` works for every uid including root). No latch
    // transition (Clear included) may be applied when the cache write fails.
    write_stage_board(other_dir.path(), "Review");
    let when_path = when_state_path(&runtime);
    std::fs::remove_file(&when_path).unwrap();
    std::fs::create_dir(&when_path).unwrap();
    assert!(tick(3).is_empty());
    assert!(
        task_record::load()
            .unwrap()
            .live(&clearing.key("clearing"))
            .unwrap()
            .1
            .condition_latches
            .contains_key(""),
        "cache-write failure must skip Clear and leave durable latch intact"
    );

    // Direction 2: restore cache file with clearing's fired entry, then fail the latch write
    // (EISDIR on `tasks.lock`) on a false tick: the dropped cache entry must be restored so both
    // stores stay in sync and retry together.
    std::fs::remove_dir(&when_path).unwrap();
    write_stage_board(other_dir.path(), "Done");
    assert!(
        tick(4).is_empty(),
        "restores fired cache entry from durable latch"
    );
    assert!(
        last_when_states(&runtime)
            .get(&clearing_id)
            .is_some_and(|state| state.fired),
        "precondition: cache holds fired=true before false tick: {:?}",
        last_when_states(&runtime)
    );

    write_stage_board(other_dir.path(), "Review");
    let lock_path = crate::disk::paths::loops_dir().join("tasks.lock");
    let _ = std::fs::remove_file(&lock_path);
    std::fs::create_dir(&lock_path).unwrap();
    assert!(tick(5).is_empty());
    assert!(
        last_when_states(&runtime)
            .get(&clearing_id)
            .is_some_and(|state| state.fired),
        "latch-write failure must restore the cache entry for a Clear key: {:?}",
        last_when_states(&runtime)
    );
    assert!(
        task_record::load()
            .unwrap()
            .live(&clearing.key("clearing"))
            .unwrap()
            .1
            .condition_latches
            .contains_key(""),
        "durable latch remains set while tasks.lock is unwritable"
    );

    // Once writable, the false tick clears both stores and a later true tick fires again.
    std::fs::remove_dir(&lock_path).unwrap();
    assert!(tick(6).is_empty());
    assert!(
        !last_when_states(&runtime).contains_key(&clearing_id),
        "cache cleared once writable: {:?}",
        last_when_states(&runtime)
    );
    assert!(
        task_record::load()
            .unwrap()
            .live(&clearing.key("clearing"))
            .unwrap()
            .1
            .condition_latches
            .is_empty(),
        "durable latch cleared once writable"
    );
    write_stage_board(other_dir.path(), "Done");
    assert_eq!(
        tick(7),
        vec!["clearing"],
        "re-armed task fires on next true"
    );
}

#[test]
fn durable_latch_upgrade_backfills_carried_fired_entries_when_not_live_or_unknown() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::durable_latch_upgrade_backfills_carried_fired_entries_when_not_live_or_unknown",
    ) {
        return;
    }
    let now = zdt(2026, 6, 24, 8, 5, 0);
    let prior = seconds_before(now.timestamp(), 60);
    let root = tempfile::tempdir().unwrap();
    let task = repeating_stage_task(root.path(), "team.stage=Done", None);
    let fp = task_record::ConditionLatch {
        when: "team.stage=Done".to_owned(),
        hold: None,
        run_dir: task.entry().run_dir(),
    };
    let matching_fired = WhenState {
        fingerprint: Some((fp.when.clone(), fp.hold, fp.run_dir.clone())),
        since: prior,
        fired: true,
    };
    let matching_unfired = WhenState {
        fired: false,
        ..matching_fired.clone()
    };
    let mismatched_fired = WhenState {
        fingerprint: Some(("team.stage=Review".to_owned(), None, fp.run_dir.clone())),
        since: prior,
        fired: true,
    };
    let tasks = one(task.clone());
    let paused = BTreeMap::from([(task.key(NAME), until(zdt(2026, 6, 24, 9, 0, 0).timestamp()))]);
    let unknown = one(Verdict {
        truth: None,
        readings: BTreeMap::new(),
        unread: BTreeMap::from([("ci".to_owned(), "room closed".to_owned())]),
    });

    // Arm 1: not-Live carry arm emits Ensure(fp) only for matching fired state without a latch.
    let (actions, _, next_when, changes) = plan(
        &tasks,
        &one(prior),
        &paused,
        &now,
        &one(matching_fired.clone()),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeSet::new(),
    );
    assert!(actions.is_empty(), "not-Live must not fire: {actions:?}");
    assert_eq!(next_when, one(matching_fired.clone()));
    assert_eq!(
        changes,
        one(LatchChange::Ensure(fp.clone())),
        "not-Live carry arm must backfill matching cache-only fired state"
    );

    for (label, state, durable) in [
        ("unfired", matching_unfired.clone(), BTreeMap::new()),
        ("mismatched", mismatched_fired.clone(), BTreeMap::new()),
        ("already latched", matching_fired.clone(), one(fp.clone())),
    ] {
        let (_, _, _, changes) = plan(
            &tasks,
            &one(prior),
            &paused,
            &now,
            &one(state),
            &durable,
            &BTreeMap::new(),
            &BTreeSet::new(),
        );
        assert!(
            changes.is_empty(),
            "not-Live `{label}` must emit no latch change: {changes:?}"
        );
    }

    // Arm 2: unknown carry arm emits Ensure(fp) only for matching fired state without a latch.
    let (actions, _, next_when, changes) = plan(
        &tasks,
        &one(prior),
        &BTreeMap::new(),
        &now,
        &one(matching_fired.clone()),
        &BTreeMap::new(),
        &unknown,
        &BTreeSet::new(),
    );
    assert!(actions.is_empty(), "unknown must not fire: {actions:?}");
    assert_eq!(next_when, one(matching_fired.clone()));
    assert_eq!(
        changes,
        one(LatchChange::Ensure(fp.clone())),
        "unknown carry arm must backfill matching cache-only fired state"
    );

    for (label, state, durable) in [
        ("unfired", matching_unfired, BTreeMap::new()),
        ("mismatched", mismatched_fired, BTreeMap::new()),
        ("already latched", matching_fired.clone(), one(fp.clone())),
    ] {
        let (_, _, _, changes) = plan(
            &tasks,
            &one(prior),
            &BTreeMap::new(),
            &now,
            &one(state),
            &durable,
            &unknown,
            &BTreeSet::new(),
        );
        assert!(
            changes.is_empty(),
            "unknown `{label}` must emit no latch change: {changes:?}"
        );
    }

    // Arm 2b: expired unmet carry arm also backfills when cache already holds fired=true.
    let mut expired_entry = task.entry().clone();
    expired_entry.expires = Some(prior);
    let expired_tasks = one(loaded(expired_entry));
    let unmet = one(Verdict {
        truth: Some(false),
        readings: BTreeMap::new(),
        unread: BTreeMap::new(),
    });
    let (actions, _, next_when, changes) = plan(
        &expired_tasks,
        &one(prior),
        &BTreeMap::new(),
        &now,
        &one(matching_fired.clone()),
        &BTreeMap::new(),
        &unmet,
        &BTreeSet::new(),
    );
    assert!(
        actions.is_empty(),
        "already-fired expired watch must not refire: {actions:?}"
    );
    assert_eq!(next_when, one(matching_fired.clone()));
    assert_eq!(
        changes,
        one(LatchChange::Ensure(fp.clone())),
        "expired carry arm must backfill matching cache-only fired state"
    );

    // End-to-end: a paused upgraded task backfills on a tick and survives lane loss + resume.
    let runtime =
        RuntimePaths::under(WorkspaceId::from_project_root(root.path()), root.path()).unwrap();
    runtime.ensure_dirs().unwrap();
    write_stage_board(root.path(), "Done");
    let binding = task.binding(NAME);
    let id = super::super::task_record_store::mutate(|records| {
        let (id, record) = records.bind(&binding);
        record.arming = Some(until(zdt(2026, 6, 24, 9, 0, 0).timestamp()));
        id.to_string()
    })
    .unwrap();
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([(id.clone(), prior)]),
    )
    .unwrap();
    write_temp_then_rename_cache(
        &when_state_path(&runtime),
        &BTreeMap::from([(id, matching_fired)]),
    )
    .unwrap();

    assert!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &now,
            LoopRunHost::Detached,
            None,
        )
        .is_empty()
    );
    assert_eq!(
        task_record::load()
            .unwrap()
            .live(&task.key(NAME))
            .unwrap()
            .1
            .condition_latches
            .get(""),
        Some(&fp),
        "paused upgrade tick persisted durable latch"
    );

    delete_runtime_lanes(&runtime);
    super::super::task_record_store::mutate(|records| {
        records.live_mut(&task.key(NAME)).unwrap().arming = None;
    })
    .unwrap();
    assert!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks.clone(),
            &zdt(2026, 6, 24, 8, 6, 0),
            LoopRunHost::Detached,
            None,
        )
        .is_empty(),
        "re-arms after lane loss"
    );
    assert!(
        fire_tasks(
            &runtime,
            Some(root.path()),
            tasks,
            &zdt(2026, 6, 24, 8, 7, 0),
            LoopRunHost::Detached,
            None,
        )
        .is_empty(),
        "resumed task must not fire a second time after reboot"
    );
}

fn dead_process_mark() -> super::super::task_record::ProcessMark {
    let mut child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = crate::proc::process_start_token(pid).unwrap_or_else(|| "0".to_owned());
    let _ = child.wait();
    super::super::task_record::ProcessMark {
        pid,
        start: Some(start),
    }
}

#[test]
fn scoped_tasks_holds_only_closed_published_or_live_marks() {
    let (_root, tasks, owned) = worktree_tasks(None);
    let mut entry = tasks[NAME].entry().clone();
    entry.when = None;
    entry.cron = Some("* * * * *".into());
    entry.each_worktree = false;
    let task = loaded(entry);
    let checkout = task.entry().run_dir();
    let one_task = one(task.clone());

    let records_with = |configure: &dyn Fn(&mut super::super::task_record::FireMark)| {
        let id = TaskId::new();
        let mut record = TaskRecord::new(task.binding(NAME));
        let mut mark = super::super::test_homes::dead_mark(FireId::new(&id), false);
        mark.once = true;
        configure(&mut mark);
        record.marks.insert(checkout.clone(), mark);
        let mut records = TaskRecords::empty();
        records.tasks.insert(id, record);
        records
    };

    let live_opener = records_with(&|mark| {
        mark.opener = Some(super::super::task_record::ProcessMark::current());
    });
    let scoped = scoped_tasks(&one_task, &live_opener, &owned);
    assert!(scoped.active.is_empty());
    assert_eq!(scoped.held_cron.len(), 1);

    let live_child = records_with(&|mark| {
        mark.child = Some(super::super::task_record::ProcessMark::current());
    });
    let scoped = scoped_tasks(&one_task, &live_child, &owned);
    assert!(scoped.active.is_empty());
    assert_eq!(scoped.held_cron.len(), 1);

    let published_run = records_with(&|mark| {
        mark.run = Some(crate::ids::WorkflowRunId::new());
    });
    let scoped = scoped_tasks(&one_task, &published_run, &owned);
    assert!(scoped.active.is_empty());
    assert_eq!(scoped.held_cron.len(), 1);

    for result in [
        LoopRunResult::Completed,
        LoopRunResult::Launched,
        LoopRunResult::Delivered,
    ] {
        let closed = records_with(&|mark| {
            mark.result = Some(result);
        });
        let scoped = scoped_tasks(&one_task, &closed, &owned);
        assert!(
            scoped.active.is_empty(),
            "closed {result:?} must still hold"
        );
        assert_eq!(scoped.held_cron.len(), 1);
    }

    let dead_empty = records_with(&|_| {});
    let scoped = scoped_tasks(&one_task, &dead_empty, &owned);
    assert_eq!(scoped.active.len(), 1);
    assert!(scoped.held_cron.is_empty());

    let dead_unverified_child = records_with(&|mark| {
        mark.child = Some(super::super::task_record::ProcessMark {
            pid: 1,
            start: None,
        });
    });
    assert_eq!(
        scoped_tasks(&one_task, &dead_unverified_child, &owned)
            .active
            .len(),
        1
    );

    let dead_exited = records_with(&|mark| {
        mark.opener = Some(dead_process_mark());
    });
    assert_eq!(
        scoped_tasks(&one_task, &dead_exited, &owned).active.len(),
        1
    );

    for result in [
        LoopRunResult::Errored,
        LoopRunResult::Failed,
        LoopRunResult::Canceled,
    ] {
        let failed = records_with(&|mark| {
            mark.result = Some(result);
        });
        assert_eq!(
            scoped_tasks(&one_task, &failed, &owned).active.len(),
            1,
            "closed {result:?} must not hold"
        );
    }

    let non_cron_entries = [
        (
            "fire-at",
            TaskEntry {
                cron: None,
                fire_at: Some(zdt(2026, 6, 24, 8, 0, 0).timestamp()),
                ..task.entry().clone()
            },
        ),
        (
            "condition",
            TaskEntry {
                cron: None,
                when: Some(vec!["team.stage=Done".into()]),
                ..task.entry().clone()
            },
        ),
        (
            "signal",
            TaskEntry {
                cron: None,
                signal: Some("agent.idle".into()),
                ..task.entry().clone()
            },
        ),
        (
            "watch",
            TaskEntry {
                cron: None,
                watch: Some(crate::config::WatchSpec::Command("true".into())),
                ..task.entry().clone()
            },
        ),
    ];
    for (label, non_cron_entry) in non_cron_entries {
        let non_cron = loaded(non_cron_entry);
        let scoped = scoped_tasks(&one(non_cron), &dead_exited, &owned);
        assert!(
            scoped.active.is_empty(),
            "dead open mark must still hold non-cron {label} row"
        );
        assert!(
            scoped.held_cron.is_empty(),
            "non-cron {label} row must not carry a held cron stamp"
        );
    }
}

#[test]
fn dead_open_mark_keeps_once_per_checkout_cron_stamp_and_fires_next_occurrence() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::dead_open_mark_keeps_once_per_checkout_cron_stamp_and_fires_next_occurrence",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = StatePaths::for_project_root(&root).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    runtime.ensure_dirs().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&root, None).unwrap();
    crate::Store::open(paths.clone(), runtime.clone())
        .unwrap()
        .record_workspace(&workspace)
        .unwrap();
    let entry = TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: root.clone(),
        once_per_checkout: Some(true),
        cron: Some("* * * * *".to_owned()),
        ..TaskEntry::default()
    };
    super::super::instances::insert(&paths, NAME, &entry).unwrap();
    let task = loaded_from(entry.clone(), super::super::catalog::TaskSource::Instance);
    let binding = task.binding(NAME);
    let task_id = super::super::task_record_store::mutate(|records| {
        let (id, record) = records.bind(&binding);
        let mut mark = super::super::test_homes::dead_mark(FireId::new(&id), true);
        mark.once = true;
        mark.opener = Some(super::super::task_record::ProcessMark::current());
        record.marks.insert(root.clone(), mark);
        id
    })
    .unwrap();
    let key = task_id.to_string();
    let t0 = zdt(2026, 6, 24, 8, 0, 0).timestamp();
    let t1 = zdt(2026, 6, 24, 8, 1, 0);
    let t2 = zdt(2026, 6, 24, 8, 2, 0);
    let settle_at = zdt(2026, 6, 24, 8, 1, 30).timestamp();

    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([(NAME.to_owned(), t0)]),
    )
    .unwrap();
    assert!(
        fire_tasks(
            &runtime,
            Some(&root),
            one(task.clone()),
            &t1,
            LoopRunHost::Detached,
            None,
        )
        .is_empty(),
        "live open mark must hold at M+1"
    );
    assert_eq!(
        last_stamps(&runtime).get(&key).copied(),
        Some(t0),
        "live hold on recurring cron must carry and rekey the stored stamp"
    );

    let dead = dead_process_mark();
    super::super::task_record_store::mutate(|records| {
        records
            .get_mut(&task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap()
            .opener = Some(dead);
    })
    .unwrap();
    assert_eq!(
        fire_tasks(
            &runtime,
            Some(&root),
            one(task.clone()),
            &t2,
            LoopRunHost::Detached,
            None,
        ),
        vec![NAME],
        "dead mark after a live-held tick must still fire at M+2"
    );
    assert_eq!(
        last_stamps(&runtime).get(&key).copied(),
        Some(t2.timestamp())
    );

    super::super::task_record_store::mutate(|records| {
        records
            .get_mut(&task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap()
            .opener = Some(super::super::task_record::ProcessMark::current());
    })
    .unwrap();
    write_temp_then_rename_cache(&state_path(&runtime), &BTreeMap::from([(key.clone(), t0)]))
        .unwrap();
    fire_due_tasks(&runtime, Some(&root), &t1, LoopRunHost::Detached, None);
    assert_eq!(
        last_stamps(&runtime).get(&key).copied(),
        Some(t0),
        "fire_due_tasks must keep the cron stamp while held at M+1"
    );
    let dead = dead_process_mark();
    super::super::task_record_store::mutate(|records| {
        records
            .get_mut(&task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap()
            .opener = Some(dead);
    })
    .unwrap();
    write_temp_then_rename_cache(&runtime.lane_path("loop-settle.json"), &Some(settle_at)).unwrap();
    fire_due_tasks(&runtime, Some(&root), &t2, LoopRunHost::Detached, None);
    assert_eq!(
        last_stamps(&runtime).get(&key).copied(),
        Some(t2.timestamp()),
        "fire_due_tasks must fire at M+2 once dead before settle pace elapses"
    );
    let settled_pace: Option<Timestamp> =
        crate::disk::atomic::read_json_cache(&runtime.lane_path("loop-settle.json"));
    assert_eq!(
        settled_pace,
        Some(settle_at),
        "fire_due_tasks must leave settle pace untouched"
    );

    let sparse_task = loaded_from(
        TaskEntry {
            cron: Some("*/5 * * * *".to_owned()),
            ..entry
        },
        super::super::catalog::TaskSource::Instance,
    );
    super::super::task_record_store::mutate(|records| {
        records
            .get_mut(&task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap()
            .opener = Some(super::super::task_record::ProcessMark::current());
    })
    .unwrap();
    write_temp_then_rename_cache(&state_path(&runtime), &BTreeMap::from([(key.clone(), t0)]))
        .unwrap();
    let t5 = zdt(2026, 6, 24, 8, 5, 0);
    let t6 = zdt(2026, 6, 24, 8, 6, 0);
    let t10 = zdt(2026, 6, 24, 8, 10, 0);
    assert!(
        fire_tasks(
            &runtime,
            Some(&root),
            one(sparse_task.clone()),
            &t5,
            LoopRunHost::Detached,
            None,
        )
        .is_empty()
    );
    assert_eq!(last_stamps(&runtime).get(&key).copied(), Some(t0));
    let dead = dead_process_mark();
    super::super::task_record_store::mutate(|records| {
        records
            .get_mut(&task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap()
            .opener = Some(dead);
    })
    .unwrap();
    assert!(
        fire_tasks(
            &runtime,
            Some(&root),
            one(sparse_task.clone()),
            &t6,
            LoopRunHost::Detached,
            None,
        )
        .is_empty(),
        "releasing a cron hold after a skipped minute must not replay it"
    );
    assert_eq!(last_stamps(&runtime).get(&key).copied(), Some(t0));
    assert_eq!(
        fire_tasks(
            &runtime,
            Some(&root),
            one(sparse_task),
            &t10,
            LoopRunHost::Detached,
            None,
        ),
        vec![NAME],
        "next matching minute after release must fire"
    );
    assert_eq!(
        last_stamps(&runtime).get(&key).copied(),
        Some(t10.timestamp())
    );
}

#[test]
fn fire_due_tasks_pass_cost_keeps_idle_free_and_liveness_local() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::fire::tests::fire_due_tasks_pass_cost_keeps_idle_free_and_liveness_local",
    ) {
        return;
    }
    use crate::testkit::host_pass::{Counter, thread_counters};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = StatePaths::for_project_root(&root).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    runtime.ensure_dirs().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(&root, None).unwrap();
    crate::Store::open(paths.clone(), runtime.clone())
        .unwrap()
        .record_workspace(&workspace)
        .unwrap();

    let measure = |now: &ZonedDateTime| -> (u64, usize, u64) {
        let spawns_before = crate::proc::testkit::spawn_count();
        let (_, decodes_before) = super::super::task_record::testkit::read_counts();
        let proc_counts = thread_counters();
        proc_counts.reset();
        fire_due_tasks(&runtime, Some(&root), now, LoopRunHost::Detached, None);
        let git_spawns = crate::proc::testkit::spawn_count() - spawns_before;
        let (_, decodes_after) = super::super::task_record::testkit::read_counts();
        let proc_stat = proc_counts.get(Counter::ProcStat);
        (git_spawns, decodes_after - decodes_before, proc_stat)
    };

    let t0 = zdt(2026, 6, 24, 8, 0, 0);
    let t1 = zdt(2026, 6, 24, 8, 0, 1);
    let t_settle = zdt(2026, 6, 24, 8, 1, 5);
    let t2 = zdt(2026, 6, 24, 8, 1, 6);
    let t3 = zdt(2026, 6, 24, 8, 1, 7);
    let t4 = zdt(2026, 6, 24, 8, 1, 8);
    let t5 = zdt(2026, 6, 24, 8, 1, 9);
    let t6 = zdt(2026, 6, 24, 8, 1, 10);
    let t7 = zdt(2026, 6, 24, 8, 1, 11);
    let t8 = zdt(2026, 6, 24, 8, 1, 12);
    let t9 = zdt(2026, 6, 24, 8, 1, 13);

    super::super::task_record_store::mutate(|_| {}).unwrap();
    fire_due_tasks(&runtime, Some(&root), &t0, LoopRunHost::Detached, None);
    assert_eq!(measure(&t1), (0, 0, 0), "idle paced pass");
    assert_eq!(measure(&t_settle), (0, 0, 0), "idle settle-elapsed pass");

    let entry = TaskEntry {
        args: vec!["true".to_owned()],
        timeout: Some("1m".to_owned()),
        root: root.clone(),
        once_per_checkout: Some(true),
        cron: Some("* * * * *".to_owned()),
        ..TaskEntry::default()
    };
    super::super::instances::insert(&paths, NAME, &entry).unwrap();
    let task = loaded_from(entry, super::super::catalog::TaskSource::Instance);
    let binding = task.binding(NAME);
    let task_id = super::super::task_record_store::mutate(|records| {
        let (id, record) = records.bind(&binding);
        let mut mark = super::super::test_homes::dead_mark(FireId::new(&id), false);
        mark.once = true;
        mark.opener = Some(super::super::task_record::ProcessMark::current());
        record.marks.insert(root.clone(), mark);
        id
    })
    .unwrap();
    fire_due_tasks(&runtime, Some(&root), &t2, LoopRunHost::Detached, None);
    let (spawns, decodes, proc_stat) = measure(&t3);
    assert_eq!((spawns, decodes), (0, 0), "live open mark");
    #[cfg(target_os = "linux")]
    assert_eq!(proc_stat, 1, "live open mark reads opener liveness once");
    #[cfg(not(target_os = "linux"))]
    let _ = proc_stat;

    super::super::task_record_store::mutate(|records| {
        let mark = records
            .get_mut(&task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap();
        mark.opener = None;
        mark.result = Some(LoopRunResult::Launched);
    })
    .unwrap();
    fire_due_tasks(&runtime, Some(&root), &t4, LoopRunHost::Detached, None);
    assert_eq!(measure(&t5), (0, 0, 0), "closed holding mark");

    super::super::task_record_store::mutate(|records| {
        let mark = records
            .get_mut(&task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap();
        mark.result = None;
        mark.run = Some(crate::ids::WorkflowRunId::new());
    })
    .unwrap();
    fire_due_tasks(&runtime, Some(&root), &t6, LoopRunHost::Detached, None);
    assert_eq!(measure(&t7), (0, 0, 0), "published workflow run mark");

    let dead = dead_process_mark();
    super::super::task_record_store::mutate(|records| {
        let mark = records
            .get_mut(&task_id)
            .unwrap()
            .marks
            .get_mut(&root)
            .unwrap();
        mark.run = None;
        mark.opener = Some(dead);
    })
    .unwrap();
    write_temp_then_rename_cache(
        &state_path(&runtime),
        &BTreeMap::from([(task_id.to_string(), t_settle.timestamp())]),
    )
    .unwrap();
    fire_due_tasks(&runtime, Some(&root), &t8, LoopRunHost::Detached, None);
    let (spawns, decodes, proc_stat) = measure(&t9);
    assert_eq!((spawns, decodes), (0, 0), "dead open mark mid-minute");
    #[cfg(target_os = "linux")]
    assert_eq!(proc_stat, 1, "dead open mark reads opener liveness once");
    #[cfg(not(target_os = "linux"))]
    let _ = proc_stat;
}
