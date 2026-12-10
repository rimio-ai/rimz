use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use rimz::agents::{AgentContext, AgentLifecycleObservation, LifecycleSignal};
use rimz::ids::{AgentKind, EventId};
use rimz::store::event::EventEnvelope;
use rimz::store::{agent_context, event_log, ingress::HookIngress};
use serde_json::{Value, json};

use crate::common::Env;

fn records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("complete work record"))
        .collect()
}

fn command(env: &Env, index: usize) -> Command {
    let mut command = env.rimz();
    command
        .args(["hooks", "apply"])
        .env("RIMZ_WORKSPACE_ID", env.workspace_id.as_str())
        .env("RIMZ_PROJECT_ROOT", &env.project_root)
        .env("RIMZ_AGENT_PID", env.agent_owner_pid().to_string())
        .env("TMUX_PANE", format!("%{}", index + 1))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn apply(env: &Env, index: usize, payload: Value, log: Option<&Path>) -> u32 {
    let mut command = command(env, index);
    if let Some(log) = log {
        command.env("RIMZ_TEST_WORK_LOG", log);
    }
    let frame = ingress(env, index, payload, &command);
    let child = env.spawn_payload(command, &serde_json::to_string(&frame).unwrap());
    let pid = child.id();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    pid
}

/// The frame a hook captured from `command`'s environment.
fn ingress(env: &Env, index: usize, mut payload: Value, command: &Command) -> HookIngress {
    payload["cwd"] = json!(env.project_root);
    payload["session_id"] = json!(format!("work-{index}"));
    let captured: BTreeMap<_, _> = command
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_str().unwrap().to_owned(),
                    value.to_str().unwrap().to_owned(),
                )
            })
        })
        .collect();
    HookIngress {
        soft_compact_claim: None,
        boot_id: rimz::proc::boot_id(),
        schema_version: "1".into(),
        event_id: EventId::new(),
        ts: Timestamp::now(),
        source: AgentKind::new_unchecked("claude"),
        event: Some(payload["hook_event_name"].as_str().unwrap().into()),
        payload: payload.to_string(),
        cwd: env.project_root.clone(),
        hook_pid: std::process::id(),
        env: captured,
    }
}

fn drain_queued_frames(
    env: &Env,
    frames: Vec<HookIngress>,
    log: &Path,
    drain_env: &[(&str, &str)],
) -> (Vec<HookIngress>, Vec<Value>) {
    let frames: Vec<_> = frames
        .into_iter()
        .map(|frame| crate::common::append_frame(env, frame).0)
        .collect();
    let store = env.store();
    let _spawning =
        rimz::disk::lock::WorkspaceLock::acquire(&store.runtime_paths().hook_drainer_spawn_lock())
            .unwrap();
    let output = env
        .rimz()
        .args(["hooks", "drain", "--project-root"])
        .arg(&env.project_root)
        .arg("--once")
        .env("RIMZ_TEST_WORK_LOG", log)
        .env("RIMZ_TEST_HOOK_DRAIN_TIMING", "1")
        .envs(drain_env.iter().copied())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let timings: Vec<_> = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|record| record.get("hook_drain_timing").cloned())
        .collect();
    assert_eq!(timings.len(), frames.len(), "{timings:?}");
    assert!(
        timings.iter().all(|timing| timing["applied"] == true),
        "{timings:?}"
    );
    let events = env.read_events();
    for frame in &frames {
        let derived = events
            .iter()
            .filter(|event| event.ingress.as_ref() == Some(&frame.event_id))
            .filter(|event| {
                matches!(
                    event.kind(),
                    rimz::store::event::EventKind::AgentLifecycle(_)
                )
            })
            .count();
        assert_eq!(derived, 1, "{events:?}");
    }
    let rows: Vec<_> = records(log)
        .into_iter()
        .filter(|row| row["command"] == "hooks apply")
        .collect();
    for row in &rows {
        let pid = row["pid"].as_u64().unwrap() as u32;
        assert_eq!(
            rimz::proc::process_liveness(pid, None),
            rimz::proc::ProcessLiveness::Dead,
            "no apply worker outlives the drain: {row}"
        );
    }
    (frames, rows)
}

fn drain_queued(
    env: &Env,
    sessions: &[usize],
    log: &Path,
    drain_env: &[(&str, &str)],
) -> (Vec<HookIngress>, Vec<Value>) {
    let frames = sessions
        .iter()
        .map(|&index| {
            let command = command(env, index);
            let payload = json!({"hook_event_name": "Stop", "last_assistant_message": "done"});
            ingress(env, index, payload, &command)
        })
        .collect();
    drain_queued_frames(env, frames, log, drain_env)
}

#[test]
fn consecutive_equal_environment_frames_share_one_apply_child() {
    let env = fixture();
    let log = env.home_root.join("run-work.jsonl");
    let rollup_bytes = std::fs::metadata(env.store().paths().rollup_cache().unwrap())
        .unwrap()
        .len();
    let (_, rows) = drain_queued(&env, &[0, 0, 0], &log, &[]);
    assert_eq!(rows.len(), 1, "one run, one apply worker: {rows:?}");
    assert_eq!(
        rows[0]["rollup_bytes_parsed"].as_u64().unwrap(),
        rollup_bytes,
        "later frames reuse the worker's held fold: {}",
        rows[0]
    );
}

#[test]
fn alternating_agents_see_only_their_own_env_cwd_and_helper_spawn_in_one_worker() {
    use std::os::unix::fs::PermissionsExt as _;

    let env = fixture();
    let log = env.home_root.join("alternating-work.jsonl");
    let wt_a = tempfile::tempdir().unwrap();
    let wt_b = tempfile::tempdir().unwrap();
    let wt_a_path = wt_a.path().canonicalize().unwrap();
    let wt_b_path = wt_b.path().canonicalize().unwrap();
    let home_a = tempfile::tempdir().unwrap();
    let home_b = tempfile::tempdir().unwrap();
    let day_a = home_a.path().join("sessions/2026/06/11");
    let day_b = home_b.path().join("sessions/2026/06/11");
    std::fs::create_dir_all(&day_a).unwrap();
    std::fs::create_dir_all(&day_b).unwrap();
    let errored_line = format!(
        "{}\n",
        json!({
            "timestamp": "2026-06-11T07:18:00.000Z",
            "type": "event_msg",
            "payload": {
                "type": "turn_error",
                "message": "You've hit your usage limit",
                "codexErrorInfo": "usageLimitExceeded"
            }
        })
    );
    let clean_line = format!(
        "{}\n",
        json!({
            "timestamp": "2026-06-11T07:18:00.000Z",
            "type": "event_msg",
            "payload": {
                "type": "agent_message",
                "message": "done"
            }
        })
    );
    for session in ["codex-a", "codex-b"] {
        std::fs::write(
            day_a.join(format!("rollout-2026-06-11T07-18-00-{session}.jsonl")),
            &errored_line,
        )
        .unwrap();
        std::fs::write(
            day_b.join(format!("rollout-2026-06-11T07-18-00-{session}.jsonl")),
            &clean_line,
        )
        .unwrap();
    }
    let shim_dir = tempfile::tempdir().unwrap();
    let git_capture = env.home_root.join("git-helper.log");
    let git_shim = shim_dir.path().join("git");
    std::fs::write(
        &git_shim,
        "#!/bin/sh\nprintf '%s|%s|%s|%s|%s\\n' \"${TMUX_PANE:-}\" \"${CODEX_HOME:-}\" \"${RIMZ_TEST_ONLY_A:-}\" \"${RIMZ_TEST_ONLY_B:-}\" \"$(pwd)\" >> \"$RIMZ_TEST_GIT_CAPTURE\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&git_shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path_value = format!("{}:/usr/bin:/bin", shim_dir.path().display());

    let make_frame = |is_a: bool| {
        let mut cmd = command(&env, if is_a { 10 } else { 21 });
        cmd.env("PATH", &path_value)
            .env("RIMZ_TEST_GIT_CAPTURE", &git_capture)
            .env(
                "CODEX_HOME",
                if is_a { home_a.path() } else { home_b.path() },
            );
        if is_a {
            cmd.env("RIMZ_TEST_ONLY_A", "only-a");
        } else {
            cmd.env("RIMZ_TEST_ONLY_B", "only-b");
        }
        let mut frame = ingress(
            &env,
            if is_a { 10 } else { 21 },
            json!({
                "hook_event_name": "Stop",
                "session_id": if is_a { "codex-a" } else { "codex-b" },
            }),
            &cmd,
        );
        frame.source = AgentKind::new_unchecked("codex");
        frame.cwd = if is_a {
            wt_a_path.clone()
        } else {
            wt_b_path.clone()
        };
        frame.payload = json!({
            "hook_event_name": "Stop",
            "session_id": if is_a { "codex-a" } else { "codex-b" },
        })
        .to_string();
        frame
    };

    let sequence = [true, false, true, false];
    let frames_in: Vec<_> = sequence.iter().map(|&is_a| make_frame(is_a)).collect();
    let (frames, rows) = drain_queued_frames(&env, frames_in, &log, &[]);
    assert_eq!(
        rows.len(),
        1,
        "alternating agents must share one apply worker: {rows:?}"
    );

    let events = env.read_events();
    for (frame, is_a) in frames.iter().zip(sequence) {
        let lifecycle = events
            .iter()
            .find(|event| event.ingress.as_ref() == Some(&frame.event_id))
            .unwrap();
        let value = serde_json::to_value(lifecycle).unwrap();
        let expected_pane = if is_a { "tmux:%11" } else { "tmux:%22" };
        assert_eq!(
            value["params"]["pane_id"], expected_pane,
            "each frame sees its own pane: {value}"
        );
        let rimz::store::event::EventKind::AgentLifecycle(payload) = lifecycle.kind() else {
            panic!("expected lifecycle event: {lifecycle:?}");
        };
        assert_eq!(
            payload.observation.worktree_path.as_deref(),
            Some(if is_a { &wt_a_path } else { &wt_b_path }.to_str().unwrap()),
            "each frame sees its own cwd: {payload:?}"
        );
        assert!(
            matches!(
                payload.observation.signal,
                LifecycleSignal::TurnEnded { errored, .. } if errored == is_a
            ),
            "each frame must decode from its own CODEX_HOME: {payload:?}"
        );
    }

    let git_lines: Vec<String> = std::fs::read_to_string(&git_capture)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(
        git_lines.len() >= 4,
        "git helper must spawn for each alternating frame: {git_lines:?}"
    );
    let mut runs = Vec::new();
    let mut seen_a_cwd = 0usize;
    let mut seen_b_cwd = 0usize;
    for line in &git_lines {
        let parts: Vec<_> = line.split('|').collect();
        assert_eq!(parts.len(), 5, "unexpected git shim line: {line}");
        if runs.last().copied() != Some(parts[0]) {
            runs.push(parts[0]);
        }
        match parts[0] {
            "%11" => {
                assert_eq!(parts[1], home_a.path().to_str().unwrap(), "{line}");
                assert_eq!(parts[2], "only-a", "{line}");
                assert_eq!(
                    parts[3], "",
                    "agent B's var must not leak into A's helper: {line}"
                );
                if parts[4] == wt_a_path.to_str().unwrap() {
                    seen_a_cwd += 1;
                }
            }
            "%22" => {
                assert_eq!(parts[1], home_b.path().to_str().unwrap(), "{line}");
                assert_eq!(
                    parts[2], "",
                    "agent A's var must not leak into B's helper: {line}"
                );
                assert_eq!(parts[3], "only-b", "{line}");
                if parts[4] == wt_b_path.to_str().unwrap() {
                    seen_b_cwd += 1;
                }
            }
            other => panic!("unexpected pane in helper spawn: {other} ({line})"),
        }
    }
    assert_eq!(
        runs,
        vec!["%11", "%22", "%11", "%22"],
        "helper spawns must alternate cleanly between A and B: {git_lines:?}"
    );
    assert!(
        seen_a_cwd >= 2,
        "helper must run in wt_a for both A frames: {git_lines:?}"
    );
    assert!(
        seen_b_cwd >= 2,
        "helper must run in wt_b for both B frames: {git_lines:?}"
    );
}

#[test]
fn multi_agent_multi_worktree_drain_uses_one_worker() {
    let env = fixture();
    let log = env.home_root.join("fleet-work.jsonl");
    let rollup_bytes = std::fs::metadata(env.store().paths().rollup_cache().unwrap())
        .unwrap()
        .len();
    let worktrees: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
    let worktree_paths: Vec<_> = worktrees
        .iter()
        .map(|dir| dir.path().canonicalize().unwrap())
        .collect();
    let homes: Vec<_> = (0..6).map(|_| tempfile::tempdir().unwrap()).collect();

    let mut frames_in = Vec::new();
    let mut expectations = Vec::new();
    for _round in 0..2 {
        for agent in 0..6 {
            let wt = &worktree_paths[agent % worktree_paths.len()];
            let is_codex = agent % 2 == 1;
            let mut cmd = command(&env, agent);
            cmd.env("RIMZ_AGENT_NAME", format!("agent-{agent}"));
            if is_codex {
                cmd.env("CODEX_HOME", homes[agent].path());
            } else {
                cmd.env("CLAUDE_CONFIG_DIR", homes[agent].path());
            }
            let mut frame = ingress(
                &env,
                agent,
                json!({
                    "hook_event_name": "Stop",
                    "last_assistant_message": "done",
                }),
                &cmd,
            );
            frame.source = AgentKind::new_unchecked(if is_codex { "codex" } else { "claude" });
            frame.cwd = wt.clone();
            frame.payload = json!({
                "hook_event_name": "Stop",
                "session_id": format!("fleet-agent-{agent}"),
                "last_assistant_message": "done",
            })
            .to_string();
            frames_in.push(frame);
            expectations.push((format!("tmux:%{}", agent + 1), wt.display().to_string()));
        }
    }

    let (frames, rows) = drain_queued_frames(&env, frames_in, &log, &[]);
    assert_eq!(
        rows.len(),
        1,
        "12 interleaved frames across 6 agents and 3 worktrees must use 1 worker: {rows:?}"
    );
    assert_eq!(
        rows[0]["rollup_bytes_parsed"].as_u64().unwrap(),
        rollup_bytes,
        "one worker parses the rollup once across all agents and worktrees: {}",
        rows[0]
    );

    let events = env.read_events();
    for (frame, (expected_pane, expected_wt)) in frames.iter().zip(expectations) {
        let lifecycle = events
            .iter()
            .find(|event| event.ingress.as_ref() == Some(&frame.event_id))
            .unwrap();
        let value = serde_json::to_value(lifecycle).unwrap();
        assert_eq!(value["params"]["pane_id"], expected_pane, "{value}");
        let rimz::store::event::EventKind::AgentLifecycle(payload) = lifecycle.kind() else {
            panic!("expected lifecycle event: {lifecycle:?}");
        };
        assert_eq!(
            payload.observation.worktree_path.as_deref(),
            Some(expected_wt.as_str()),
            "{payload:?}"
        );
    }
}

#[test]
fn the_run_cap_ends_an_apply_child() {
    let env = fixture();
    let log = env.home_root.join("run-work.jsonl");
    let (_, rows) = drain_queued(
        &env,
        &[0, 0, 0],
        &log,
        &[("RIMZ_TEST_HOOK_APPLY_RUN_CAP", "2")],
    );
    assert_eq!(rows.len(), 2, "cap + 1 frames: {rows:?}");
}

fn fixture() -> Env {
    fixture_with_history(12)
}

fn fixture_with_history(closed: usize) -> Env {
    let env = Env::new();
    env.record(&env.project_root);
    let store = env.store();
    rimz::testkit::fleet::seed_history_carryover(&store, closed, 256).unwrap();
    for index in 0..closed {
        let id = format!("history-{index}");
        let observation =
            AgentLifecycleObservation::new(Some(id.clone().into()), LifecycleSignal::Ended);
        event_log::append(
            &store.paths().events_log,
            &EventEnvelope::agent_lifecycle(
                env.workspace_id.clone(),
                id,
                "claude",
                "SessionEnd",
                &observation,
            ),
        )
        .unwrap();
    }
    for index in 0..3 {
        apply(
            &env,
            index,
            json!({"hook_event_name": "SessionStart", "source": "startup"}),
            None,
        );
        agent_context::write(
            store.runtime_paths(),
            "claude",
            &format!("work-{index}"),
            &AgentContext::new("claude", Timestamp::now()),
            None,
            false,
        )
        .unwrap();
    }
    let snapshot = store.snapshot_cached().unwrap();
    assert_eq!(
        snapshot
            .agents
            .iter()
            .filter(|a| a.ended_at.is_none())
            .count(),
        3
    );
    assert_eq!(snapshot.fenced_sessions.len(), closed);
    env
}

fn cold_frame(payload: Value, assemblies: u64, rows_materialized: u64, config_loads: u64) {
    let small = frame_work(
        12,
        payload.clone(),
        assemblies,
        rows_materialized,
        config_loads,
    );
    let large = frame_work(120, payload, assemblies, rows_materialized, config_loads);
    assert_eq!(
        large, small,
        "(fold row copies, materialized rows) must not grow with retained history"
    );
}

fn frame_work(
    closed: usize,
    payload: Value,
    assemblies: u64,
    rows_materialized: u64,
    config_loads: u64,
) -> (u64, u64) {
    let env = fixture_with_history(closed);
    let log = env.home_root.join("work.jsonl");
    let rollup_bytes = std::fs::metadata(env.store().paths().rollup_cache().unwrap())
        .unwrap()
        .len();
    let pid = apply(&env, 0, payload, Some(&log));
    let rows = records(&log);
    let rows: Vec<_> = rows.iter().filter(|row| row["pid"] == pid).collect();
    assert_eq!(
        rows.len(),
        1,
        "one returning apply writes one record: {rows:?}"
    );
    let row = rows[0];
    assert_eq!(row["command"], "hooks apply");
    assert_eq!(row["ppid"], std::process::id());
    assert!(row["ended_ms"].as_u64().unwrap() >= row["started_ms"].as_u64().unwrap());
    assert!(row["user_us"].as_u64().unwrap() + row["sys_us"].as_u64().unwrap() > 0);
    for field in [
        "max_rss_kb",
        "minor_faults",
        "spawns",
        "fsyncs",
        "event_log_bytes_read",
        "carryover_bytes_parsed",
        "rollup_rows_materialized",
        "fold_row_copies",
        "snapshot_publishes",
        "latest_bytes_parsed",
        "marker_reads",
    ] {
        assert!(row[field].is_u64(), "{field}: {row}");
    }
    // Cached reads assemble once before the lifecycle append and once after its commit.
    assert_eq!(row["snapshot_assemblies"], assemblies, "{row}");
    assert_eq!(row["rollup_rows_materialized"], rows_materialized, "{row}");
    // Settings reads use the memoized core-only and loop-file readers.
    assert_eq!(row["machine_config_loads"], config_loads, "{row}");
    // One cold rollup parse per apply process; later reads share the held fold.
    assert_eq!(
        row["rollup_bytes_parsed"].as_u64().unwrap() / rollup_bytes,
        1,
        "{row}"
    );
    assert_eq!(
        row["rollup_bytes_parsed"].as_u64().unwrap() % rollup_bytes,
        0,
        "{row}"
    );
    (
        row["fold_row_copies"].as_u64().unwrap(),
        row["rollup_rows_materialized"].as_u64().unwrap(),
    )
}

#[test]
fn cold_prompt_reports_process_work() {
    cold_frame(
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "inspect the repository"}),
        2,
        // Two three-row runtime projections and three own-row reads; Audit borrows.
        9,
        0,
    );
}

#[test]
fn cold_read_reports_process_work() {
    cold_frame(
        json!({"hook_event_name": "PostToolUse", "tool_name": "Read",
        "tool_input": {"file_path": "README.md"}, "tool_response": "contents"}),
        2,
        // Two three-row runtime projections and two own-row reads; Audit borrows.
        8,
        0,
    );
}

#[test]
fn cold_stop_reports_process_work() {
    cold_frame(
        json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
        2,
        // Two three-row runtime projections and two own-row reads; Audit borrows.
        // This cold Stop has no queued dispatch or context-row join.
        8,
        // Core defaults/accounts/attention and the lifecycle task catalog read only their files.
        0,
    );
}

#[test]
fn cold_team_stop_with_pending_message_avoids_machine_config_loads() {
    use rimz::store::message::{DeliveryGate, MessageRecord};

    let env = fixture();
    let store = env.store();
    let mut observation =
        AgentLifecycleObservation::new(Some("work-0".into()), LifecycleSignal::Registered);
    observation.launch.team = Some("forge".to_owned());
    store
        .append_event(&EventEnvelope::agent_lifecycle(
            env.workspace_id.clone(),
            "work-0",
            "claude",
            "SessionStart",
            &observation,
        ))
        .unwrap();
    let message = MessageRecord::new_for_card(
        env.workspace_id.clone(),
        AgentKind::new_unchecked("claude"),
        "work-0".into(),
        None,
        "continue the task".to_owned(),
        DeliveryGate::Done,
    );
    let workspace = env.resolve_workspace(&env.project_root);
    store
        .queue_message(&message, &workspace.session_name)
        .unwrap();
    assert!(store.audit_rows().unwrap().iter().any(|agent| {
        agent.agent_id.as_str() == "work-0" && agent.team.as_deref() == Some("forge")
    }));
    let log = env.home_root.join("team-work.jsonl");
    let pid = apply(
        &env,
        0,
        json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
        Some(&log),
    );
    let rows = records(&log);
    let row = rows.iter().find(|row| row["pid"] == pid).unwrap();
    assert_eq!(row["machine_config_loads"], 0, "{row}");
}

#[test]
fn feed_carries_the_work_log_to_the_drainers_apply_child() {
    let env = fixture();
    let log = env.home_root.join("work.jsonl");
    let mut command = env.hook_command("claude");
    command
        .env("RIMZ_TEST_WORK_LOG", &log)
        .env("RIMZ_TEST_HOOK_DRAIN_IDLE_MS", "50")
        .env("TMUX_PANE", "%1");
    let child = env.spawn_payload(
        command,
        &json!({
            "hook_event_name": "Stop", "session_id": "work-0", "cwd": env.project_root,
            "last_assistant_message": "done",
        })
        .to_string(),
    );
    let feed_pid = child.id();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let deadline = Instant::now() + Duration::from_secs(30);
    let rows = loop {
        let rows = records(&log);
        if rows.iter().any(|row| row["command"] == "hooks drain") || Instant::now() >= deadline {
            break rows;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let applies: Vec<_> = rows
        .iter()
        .filter(|row| row["command"] == "hooks apply")
        .collect();
    assert_eq!(
        applies.len(),
        1,
        "one queued frame, one apply record: {rows:?}"
    );
    let drainer = applies[0]["ppid"].as_u64().unwrap() as u32;
    assert_ne!(drainer, feed_pid);
    assert_ne!(drainer, std::process::id());
    assert!(
        rows.iter()
            .any(|row| row["pid"] == drainer && row["command"] == "hooks drain"),
        "the apply child's parent is the returning drainer: {rows:?}"
    );
}

#[test]
fn errors_log_the_parsed_command_without_positional_values() {
    let env = Env::new();
    let log = env.home_root.join("work.jsonl");
    let mut child = env
        .rimz()
        .args(["agents", "show", "@work-log-private-positional"])
        .env("RIMZ_TEST_WORK_LOG", &log)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    assert!(!child.wait().unwrap().success());
    let rows = records(&log);
    assert_eq!(
        rows.len(),
        1,
        "a returning error writes exactly one record: {rows:?}"
    );
    assert_eq!(rows[0]["pid"], pid);
    assert_eq!(rows[0]["command"], "agents show");
    assert!(
        !std::fs::read_to_string(log)
            .unwrap()
            .contains("private-positional")
    );
}
