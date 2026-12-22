use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rimz::sidebar::consumer::{PublishedSnapshotReader, RollupCursor};
use rimz::sidebar::produce::refresh_producer_caches;
use rimz::sidebar::refresh::ProducerRefreshState;
use rimz::testkit::{
    lane_cache_read_counts, parse_cache_read_counts, read_cached_json, run_record_reads,
    task_record_read_counts, workflow_run_record_reads,
};
use sha2::{Digest, Sha256};

#[test]
fn stamped_files_reparse_replacements_appends_rewrites_and_recovered_negatives() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("value.json");
    let mut values = Vec::new();
    let mut parses = Vec::new();
    let before = parse_cache_read_counts();
    for step in 0..6 {
        match step {
            0 => {}
            1 => fs::write(&path, b"1").unwrap(),
            2 => {
                let old = File::open(&path).unwrap();
                let mtime = old.metadata().unwrap().modified().unwrap();
                let replacement = dir.path().join("replacement");
                fs::write(&replacement, b"2").unwrap();
                File::options()
                    .write(true)
                    .open(&replacement)
                    .unwrap()
                    .set_modified(mtime)
                    .unwrap();
                fs::rename(&replacement, &path).unwrap();
                drop(old);
            }
            3 => {
                OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(b"3")
                    .unwrap();
            }
            4 | 5 => {
                fs::write(&path, if step == 4 { b"{{" } else { b"24" }).unwrap();
                File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_times(
                        FileTimes::new()
                            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100 + step)),
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let value = read_cached_json(&path).unwrap();
        values.push(value.as_deref().and_then(serde_json::Value::as_u64));
        let warm = read_cached_json(&path).unwrap();
        if let (Some(value), Some(warm)) = (value, warm) {
            assert!(
                Arc::ptr_eq(&value, &warm),
                "step {step} must share the parse"
            );
        }
        parses.push(parse_cache_read_counts().1 - before.1);
    }
    assert_eq!(values, [None, Some(1), Some(2), Some(23), None, Some(24)]);
    assert_eq!(parses, [0, 1, 2, 3, 4, 5]);
    assert_eq!(parse_cache_read_counts().0 - before.0, 12);
}

#[test]
fn warm_fold_and_enforcement_over_200_agents_parse_nothing() {
    let logs = tempfile::NamedTempFile::new().unwrap();
    let _subscriber = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(Arc::new(logs.reopen().unwrap()))
            .finish(),
    );
    let harness = crate::common::Harness::new();
    let paths = harness.store.paths();
    let runtime = &harness.runtime_paths;
    let frame = rimz::testkit::fleet::seed_scale_room(
        paths,
        runtime,
        rimz::testkit::fleet::ScaleRoom {
            agents: 200,
            panes: 200,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let agents = harness.store.snapshot().unwrap().agents;
    let mut queue = Vec::new();
    let mut history = Vec::new();
    for (slot, agent) in agents.iter().enumerate() {
        let mut digest = Sha256::new();
        digest.update(agent.kind.as_str().as_bytes());
        digest.update([0]);
        digest.update(agent.agent_id.as_str().as_bytes());
        let digest = hex::encode(digest.finalize());
        let digest = &digest[..32];
        if slot % 3 != 0 {
            rimz::harness::budget::write_ledger(
                runtime,
                &agent.kind,
                &agent.agent_id,
                &rimz::harness::budget::BudgetLedger::new("10".parse().unwrap()),
            )
            .unwrap();
            if slot % 3 == 2 {
                fs::write(runtime.lane_path(format!("budget.{digest}.json")), b"{").unwrap();
            }
            let park = if slot % 3 == 1 {
                serde_json::to_vec(&serde_json::json!({
                    "kind": {"park": "rate_limit", "deadline": "2099-01-01T00:00:00Z"},
                    "parked_at_activity": agent.last_activity,
                    "retries": 0,
                }))
                .unwrap()
            } else {
                b"{".to_vec()
            };
            fs::write(
                runtime.lane_path(format!("auto-continue.{digest}.json")),
                park,
            )
            .unwrap();
        }
        let mut message = rimz::store::message::MessageRecord::new(
            paths.workspace_id.clone(),
            agent,
            "human input".to_owned(),
            rimz::store::message::DeliveryGate::Done,
        );
        serde_json::to_writer(&mut queue, &message).unwrap();
        queue.push(b'\n');
        message.status = rimz::store::message::MessageStatus::Delivered;
        serde_json::to_writer(&mut history, &message).unwrap();
        history.push(b'\n');
        rimz::store::agent_context::write(
            runtime,
            agent.kind.as_str(),
            agent.agent_id.as_str(),
            &rimz::agents::AgentContext::new("test", jiff::Timestamp::now()),
            None,
            false,
        )
        .unwrap();
    }
    queue.extend_from_slice(b"{\"message_id\"");
    fs::create_dir_all(&paths.messages_dir).unwrap();
    fs::write(paths.message_queue_file(), queue).unwrap();
    fs::create_dir_all(&paths.message_history_dir).unwrap();
    fs::write(paths.message_history_dir.join("2026-01-01.jsonl"), history).unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("budget.scopes.json"),
        &rimz::harness::budget::BudgetScopeState::default(),
    )
    .unwrap();
    for scope in [
        rimz::harness::budget::DailyBudgetScope::Fleet,
        rimz::harness::budget::DailyBudgetScope::Account("claude@default".parse().unwrap()),
    ] {
        scope
            .write_ledger(runtime, paths, &Default::default())
            .unwrap();
    }
    let mut park_config = rimz::config::MachineConfig::default();
    park_config.resume.auto_continue = true;
    let read_parks = || rimz::testkit::park_demotion(&harness.store, &park_config, &agents);
    read_parks();
    let mut reader =
        PublishedSnapshotReader::new(runtime.clone(), frame.session_name.clone(), None);
    reader.read(paths).unwrap();
    read_parks();
    let before = parse_cache_read_counts();
    reader.read(paths).unwrap();
    read_parks();
    let after = parse_cache_read_counts();
    assert!(
        after.0 - before.0 >= 200,
        "every ledger, including missing ones, is stat'd"
    );
    assert_eq!(after.1 - before.1, 0, "warm fold reparsed unchanged files");

    let mut cursor = RollupCursor::new();
    let mut refresh = ProducerRefreshState::default();
    for _ in 0..2 {
        refresh_producer_caches(
            super::workspace_for_refresh(&mut cursor, paths, runtime, &frame),
            Some(&frame),
            paths,
            runtime,
            &rimz::diag::DiagSink::disabled(),
            &mut refresh,
        )
        .unwrap();
    }
    let before = parse_cache_read_counts();
    let sidecars = rimz::testkit::sidecar_read_counts();
    refresh_producer_caches(
        super::workspace_for_refresh(&mut cursor, paths, runtime, &frame),
        Some(&frame),
        paths,
        runtime,
        &rimz::diag::DiagSink::disabled(),
        &mut refresh,
    )
    .unwrap();
    let after = parse_cache_read_counts();
    assert!(
        after.0 - before.0 >= 400,
        "both fold and enforcement must use stamped readers"
    );
    assert_eq!(
        after.1 - before.1,
        0,
        "warm enforcement reparsed unchanged files"
    );
    assert_eq!(
        rimz::testkit::sidecar_read_counts().2 - sidecars.2,
        0,
        "warm ctx reads must not parse"
    );
    let logs = fs::read_to_string(logs.path()).unwrap();
    assert_eq!(
        logs.matches("skipping torn trailing message queue record")
            .count(),
        1,
        "{logs}"
    );
}

#[test]
fn warm_auto_continue_over_200_agents_reads_no_unchanged_park_bytes() {
    use rimz::agents::{AgentContext, AgentStatus, AgentTurnError, TurnErrorClass};
    use rimz::testkit::host_pass::{Counter, thread_counters};

    let harness = crate::common::Harness::new();
    let runtime = &harness.runtime_paths;
    let now = jiff::Timestamp::from_second(10_000).unwrap();
    let mut agents = Vec::new();
    for slot in 0..200 {
        let mut agent = rimz::testkit::agent_state("claude", &format!("warm{slot}"), now);
        agent.status = AgentStatus::Idle;
        if slot % 3 == 1 {
            let mut digest = Sha256::new();
            digest.update(agent.kind.as_str().as_bytes());
            digest.update([0]);
            digest.update(agent.agent_id.as_str().as_bytes());
            let digest = hex::encode(digest.finalize());
            fs::write(
                runtime.lane_path(format!("auto-continue.{}.json", &digest[..32])),
                serde_json::to_vec(&serde_json::json!({
                    "kind": {"park": "rate_limit", "deadline": "2099-01-01T00:00:00Z"},
                    "parked_at_activity": now,
                    "retries": 0,
                }))
                .unwrap(),
            )
            .unwrap();
        } else if slot % 3 == 2 {
            agent.status = AgentStatus::Running;
            agent.last_activity = jiff::Timestamp::from_second(9_999).unwrap();
            let mut context = AgentContext::new("claude", now);
            context.turn_error = Some(AgentTurnError {
                model: None,
                ended_turn: false,
                class: TurnErrorClass::PausedOverloaded,
                at: now,
                label: None,
                refill_at: None,
            });
            agent.context = Some(context);
            assert!(agent.displayed_turn_error(now).is_some());
        }
        agents.push(agent);
    }
    let snapshot = rimz::store::snapshot::SidebarSnapshot::build_with_agents(
        runtime.workspace_id.clone(),
        agents,
        now,
    );
    let mut config = rimz::config::MachineConfig::default();
    config.resume.auto_continue = true;
    rimz::testkit::resume_parked(&harness.store, &config, &snapshot);
    rimz::testkit::resume_parked(&harness.store, &config, &snapshot);
    let counters = thread_counters();
    let reads = counters.get(Counter::ParkRead);
    let parses = parse_cache_read_counts().1;
    rimz::testkit::resume_parked(&harness.store, &config, &snapshot);
    assert_eq!(counters.get(Counter::ParkRead) - reads, 0);
    assert_eq!(parse_cache_read_counts().1 - parses, 0);
}

#[test]
fn refresher_keeps_held_fold_context_cached() {
    let harness = crate::common::Harness::new();
    let paths = harness.store.paths();
    let runtime = &harness.runtime_paths;
    let frame = rimz::testkit::fleet::seed_scale_room(
        paths,
        runtime,
        rimz::testkit::fleet::ScaleRoom {
            agents: 2,
            panes: 2,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let snapshot = harness.store.snapshot().unwrap();
    let held = &snapshot.agents[0];
    let mut context = rimz::agents::AgentContext::new("test", jiff::Timestamp::now());
    context.model_id = Some("retained-model".to_owned());
    rimz::store::agent_context::write(
        runtime,
        held.kind.as_str(),
        held.agent_id.as_str(),
        &context,
        None,
        false,
    )
    .unwrap();
    rimz::store::hibernate::record(
        paths,
        rimz::store::hibernate::Entry {
            kind: held.kind.clone(),
            agent_id: held.agent_id.clone(),
            pane_id: frame.to_pane_refs()[0].pane_id.clone(),
            scope: Default::default(),
            provider_pid: 1,
            frozen_at: jiff::Timestamp::now(),
            anon_at_freeze: 0,
            step: 0,
            wake_error: None,
            reclaimed_bytes: 0,
            stage: rimz::store::hibernate::Stage::Swap,
            unloaded_at: None,
            wrapper_pid: None,
            wrapper_start: None,
        },
    )
    .unwrap();
    let mut reader =
        PublishedSnapshotReader::new(runtime.clone(), frame.session_name.clone(), None);
    let first = reader.read(paths).unwrap();
    let row = first
        .agents
        .iter()
        .find(|agent| agent.agent_id == held.agent_id)
        .unwrap();
    assert!(
        row.hibernation.is_some(),
        "the test requires a held context read"
    );
    assert_eq!(
        row.context
            .as_ref()
            .and_then(|context| context.model_id.as_deref()),
        Some("retained-model")
    );
    let mut cursor = RollupCursor::new();
    let mut refresh = ProducerRefreshState::default();
    for _ in 0..2 {
        refresh_producer_caches(
            super::workspace_for_refresh(&mut cursor, paths, runtime, &frame),
            Some(&frame),
            paths,
            runtime,
            &rimz::diag::DiagSink::disabled(),
            &mut refresh,
        )
        .unwrap();
    }
    let after = reader.read(paths).unwrap();
    let row = after
        .agents
        .iter()
        .find(|agent| agent.agent_id == held.agent_id)
        .unwrap();
    assert_eq!(
        row.context
            .as_ref()
            .and_then(|context| context.model_id.as_deref()),
        Some("retained-model"),
        "a due-session scan must not evict another consumer's held context"
    );
}

#[test]
fn warm_idle_refresher_and_timer_maintenance_parse_task_record_zero_times() {
    const PRIVATE_HOME_ENV: &str = "RIMZ_TEST_TASK_RECORD_PARSE_CACHE_CHILD";
    if std::env::var_os(PRIVATE_HOME_ENV).is_none() {
        let env = crate::common::Env::new();
        let output = env
            .rimz_at(&std::env::current_exe().unwrap())
            .args([
                "--exact",
                "performance::parse_cache::warm_idle_refresher_and_timer_maintenance_parse_task_record_zero_times",
                "--nocapture",
            ])
            .env(PRIVATE_HOME_ENV, "1")
            .env("RIMZ_OAUTH_USAGE_OFFLINE", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "the child must run exactly this test:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let home = std::path::PathBuf::from(std::env::var_os("RIMZ_HOME").unwrap());
    let work = tempfile::Builder::new()
        .prefix("tr")
        .tempdir_in("/tmp")
        .unwrap();
    let project_root = work.path().join("project");
    fs::create_dir_all(&project_root).unwrap();
    let resolved =
        rimz::workspace::WorkspaceResolver::resolve_under(&project_root, None, &home).unwrap();
    let state_paths = rimz::StatePaths::for_project_root_under(&project_root, &home).unwrap();
    let runtime_paths =
        rimz::RuntimePaths::for_state_under(&state_paths, &work.path().join("runtime"));
    let store = rimz::Store::open(state_paths, runtime_paths.clone()).unwrap();
    store.record_workspace(&resolved).unwrap();
    let paths = store.paths();
    let runtime = &runtime_paths;
    let frame = rimz::testkit::fleet::seed_scale_room(
        paths,
        runtime,
        rimz::testkit::fleet::ScaleRoom {
            agents: 0,
            panes: 1,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let loops_dir = rimz::disk::paths::loops_dir();
    fs::create_dir_all(&loops_dir).unwrap();
    let retired_id = rimz::ids::TaskId::new();
    let retired_fire = rimz::ids::FireId::new(&retired_id);
    let tasks_json = serde_json::json!({
        "version": 1,
        "tasks": {
            retired_id.as_str(): {
                "binding": { "scope": "machine", "name": "archived-task" },
                "retired_at": "2026-01-01T00:00:00Z",
                "marks": {
                    "/tmp/unrelated-checkout": {
                        "fire": retired_fire.as_str(),
                        "at": "2026-01-01T00:00:00Z",
                        "scope": "worktree",
                        "result": "completed"
                    }
                }
            }
        }
    });
    rimz::disk::atomic::write_temp_then_rename(&loops_dir.join("tasks.json"), &tasks_json).unwrap();

    let mut cursor = RollupCursor::new();
    let mut refresh = ProducerRefreshState::default();
    let now_first = jiff::Timestamp::from_second(10_000)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let now_second = jiff::Timestamp::from_second(10_001)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);

    let cold_before = task_record_read_counts();
    refresh_producer_caches(
        super::workspace_for_refresh(&mut cursor, paths, runtime, &frame),
        Some(&frame),
        paths,
        runtime,
        &rimz::diag::DiagSink::disabled(),
        &mut refresh,
    )
    .unwrap();
    let ci_source = rimz::harness::when::CiSource::read(runtime);
    rimz::harness::schedule::fire::fire_due_tasks(
        runtime,
        Some(&project_root),
        &now_first,
        rimz::harness::schedule::fire::LoopRunHost::Detached,
        Some(&ci_source),
    );
    let cold_after = task_record_read_counts();
    assert!(
        cold_after.1 - cold_before.1 >= 1,
        "cold pass must decode tasks.json at least once (loads={}, parses={})",
        cold_after.0 - cold_before.0,
        cold_after.1 - cold_before.1,
    );

    let before = task_record_read_counts();
    refresh_producer_caches(
        super::workspace_for_refresh(&mut cursor, paths, runtime, &frame),
        Some(&frame),
        paths,
        runtime,
        &rimz::diag::DiagSink::disabled(),
        &mut refresh,
    )
    .unwrap();
    let after_refresh = task_record_read_counts();
    let ci_source = rimz::harness::when::CiSource::read(runtime);
    rimz::harness::schedule::fire::fire_due_tasks(
        runtime,
        Some(&project_root),
        &now_second,
        rimz::harness::schedule::fire::LoopRunHost::Detached,
        Some(&ci_source),
    );
    let after = task_record_read_counts();

    assert!(
        after_refresh.0 - before.0 >= 2,
        "warm idle refresh must load tasks.json (shared probe_demand, bookings): loads={} parses={}",
        after_refresh.0 - before.0,
        after_refresh.1 - before.1,
    );
    assert!(
        after.0 - after_refresh.0 >= 1,
        "warm timer maintenance must load tasks.json (fire_tasks): loads={} parses={}",
        after.0 - after_refresh.0,
        after.1 - after_refresh.1,
    );
    assert_eq!(
        after.1 - before.1,
        0,
        "warm idle refresh plus timer maintenance must decode unchanged tasks.json zero times (refresh loads={}, refresh parses={}, timer loads={}, timer parses={})",
        after_refresh.0 - before.0,
        after_refresh.1 - before.1,
        after.0 - after_refresh.0,
        after.1 - after_refresh.1,
    );
}

struct StoreScanRoom {
    project_root: std::path::PathBuf,
    store: rimz::Store,
    runtime: rimz::RuntimePaths,
    frame: rimz::sidebar::frame::PaneFrame,
    open_workflows: Vec<rimz::store::workflow_run::Record>,
    seeded_now_ms: u64,
}

fn seed_store_scan_room(
    home: &std::path::Path,
    work: &std::path::Path,
    workflow_runs: usize,
    open_watches: usize,
    terminal_runs: usize,
    tick_at: jiff::Timestamp,
) -> StoreScanRoom {
    let project_root = work.join("project");
    fs::create_dir_all(&project_root).unwrap();
    let resolved =
        rimz::workspace::WorkspaceResolver::resolve_under(&project_root, None, home).unwrap();
    let state_paths = rimz::StatePaths::for_project_root_under(&project_root, home).unwrap();
    let runtime = rimz::RuntimePaths::for_state_under(&state_paths, &work.join("runtime"));
    let store = rimz::Store::open(state_paths, runtime.clone()).unwrap();
    store.record_workspace(&resolved).unwrap();
    let frame = rimz::testkit::fleet::seed_scale_room(
        store.paths(),
        &runtime,
        rimz::testkit::fleet::ScaleRoom {
            agents: 0,
            panes: 1,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();
    let mut open_workflows = Vec::new();
    let mut tick_stamps = std::collections::BTreeMap::new();
    for slot in 0..workflow_runs {
        let mut rec = crate::common::workflow_run::record(
            &format!("flow-{slot}"),
            &project_root,
            rimz::store::workflow_run::Starter::Hand,
        );
        rec.created_at = jiff::Timestamp::from_second(5_000 + slot as i64).unwrap();
        if slot < open_watches {
            let step = rimz::store::workflow_run::OpenStep {
                number: 1,
                parent: None,
                block: "watch".to_owned(),
                object: serde_json::json!({ "when": "pr[main]=open" }),
                digest: String::new(),
                phase: None,
                summary: "watch pr".to_owned(),
                opened: rec.created_at,
                attempt: 0,
                expires: None,
                paused: None,
                work: rimz::store::workflow_run::Work::Watch,
                last_look: None,
            };
            rec.open.insert(1, step);
            tick_stamps.insert(rec.id.clone(), tick_at);
            crate::common::workflow_run::seed(store.paths(), &rec);
            open_workflows.push(rec);
        } else {
            let rec = crate::common::workflow_run::ended(
                rec,
                rimz::store::workflow_run::Ending::Done {
                    result: serde_json::Value::Null,
                },
            );
            crate::common::workflow_run::seed(store.paths(), &rec);
        }
    }
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("workflow-tick.json"),
        &tick_stamps,
    )
    .unwrap();
    for slot in 0..terminal_runs {
        let mut run = rimz::store::run::RunRecord::new(
            store.paths().workspace_id.clone(),
            rimz::ids::AgentKind::new_unchecked("claude"),
            rimz::agents::PermissionMode::Auto,
            format!("task-{slot}"),
            project_root.clone(),
        );
        run.status = rimz::store::run::RunStatus::Completed;
        run.completed_at = Some(tick_at);
        rimz::harness::run::create(store.paths(), &run).unwrap();
    }
    let seeded_now_ms = rimz::utils::time::unix_now_ms();
    let project_root_key = project_root.to_string_lossy().into_owned();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.diff_stats_path(),
        &serde_json::json!({
            "entries": {
                &project_root_key: {
                    "refreshed_at_ms": seeded_now_ms,
                    "commit_refreshed_at_ms": seeded_now_ms,
                }
            }
        }),
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("group-roots.json"),
        &serde_json::json!({
            "refreshed_at_ms": seeded_now_ms,
            "roots": [&project_root],
            "marker_names": {},
        }),
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("cohort-spend.json"),
        &serde_json::json!({
            "version": 3,
            "refreshed_at_ms": seeded_now_ms,
            "groups": {},
        }),
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("pipeline.json"),
        &serde_json::json!({ "version": 2, "groups": {} }),
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("bookings.json"),
        &serde_json::json!({ "version": 5, "bookings": [] }),
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("launched.json"),
        &serde_json::json!({ "version": 3, "launched": [] }),
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("keep-warm.json"),
        &serde_json::json!({ "version": 1, "horizons": {} }),
    )
    .unwrap();
    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("pr-state.json"),
        &serde_json::json!({
            "states": {},
            "branch_ci": {},
            "path_repos": { &project_root_key: "<unsupported>" },
            "repos": {
                "<unsupported>": {
                    "refreshed_at_ms": seeded_now_ms,
                    "ok": true,
                    "last_ok_at_ms": seeded_now_ms,
                }
            },
        }),
    )
    .unwrap();
    StoreScanRoom {
        project_root,
        store,
        runtime,
        frame,
        open_workflows,
        seeded_now_ms,
    }
}

#[derive(Debug)]
struct StoreScanCounts {
    workflow_runs: usize,
    terminal_runs: usize,
    cold_workflows: usize,
    cold_runs: usize,
    cold_lanes: usize,
    warm_workflows: usize,
    warm_runs: usize,
    warm_lane_loads: usize,
    warm_lanes: usize,
    commit_workflows: usize,
    commit_runs: usize,
    commit_lanes: usize,
    lane_write_workflows: usize,
    lane_write_runs: usize,
    lane_write_lanes: usize,
}

fn measure_store_scan_size(
    home: &std::path::Path,
    workflow_runs: usize,
    open_watches: usize,
    terminal_runs: usize,
) -> StoreScanCounts {
    let work = tempfile::Builder::new()
        .prefix("ss")
        .tempdir_in("/tmp")
        .unwrap();
    let stray_git = work
        .path()
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|git| git.exists());
    assert_eq!(
        stray_git, None,
        "a `.git` above the project makes the PR refresh rewrite a lane file: remove it"
    );
    let tick_base = jiff::Timestamp::from_second(10_000).unwrap();
    let room = seed_store_scan_room(
        home,
        work.path(),
        workflow_runs,
        open_watches,
        terminal_runs,
        tick_base,
    );
    let paths = room.store.paths();
    let runtime = &room.runtime;
    let mut cursor = RollupCursor::new();
    let mut refresh = ProducerRefreshState::default();
    let mut run_round = |second: i64| -> (usize, usize, usize, usize) {
        let now = jiff::Timestamp::from_second(second)
            .unwrap()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC);
        let wf_before = workflow_run_record_reads();
        let run_before = run_record_reads();
        let lane_before = lane_cache_read_counts();
        let workspace = super::workspace_for_refresh(&mut cursor, paths, runtime, &room.frame);
        refresh_producer_caches(
            workspace,
            Some(&room.frame),
            paths,
            runtime,
            &rimz::diag::DiagSink::disabled(),
            &mut refresh,
        )
        .unwrap();
        let ci_source = rimz::harness::when::CiSource::read(runtime);
        rimz::harness::schedule::fire::fire_due_tasks(
            runtime,
            Some(&room.project_root),
            &now,
            rimz::harness::schedule::fire::LoopRunHost::Detached,
            Some(&ci_source),
        );
        let lane_after = lane_cache_read_counts();
        (
            workflow_run_record_reads() - wf_before,
            run_record_reads() - run_before,
            lane_after.0 - lane_before.0,
            lane_after.1 - lane_before.1,
        )
    };

    let (cold_workflows, cold_runs, _, cold_lanes) = run_round(10_000);
    let (warm_workflows, warm_runs, warm_lane_loads, warm_lanes) = run_round(10_001);

    let target = &room.open_workflows[0];
    let mut next = target.clone();
    next.covered = Some(next.covered.unwrap_or(0) + 1);
    let guard = rimz::disk::lock::WorkspaceLock::acquire(&paths.workspace_lock).unwrap();
    rimz::store::workflow_run::commit(
        &paths.workflow_run(&target.id),
        target,
        next,
        &[],
        &[],
        &[],
        &guard,
    )
    .unwrap();
    drop(guard);

    let (commit_workflows, commit_runs, _, commit_lanes) = run_round(10_002);

    rimz::disk::atomic::write_temp_then_rename_cache(
        &runtime.lane_path("cohort-spend.json"),
        &serde_json::json!({
            "version": 3,
            "refreshed_at_ms": room.seeded_now_ms + 1,
            "groups": {},
        }),
    )
    .unwrap();

    let (lane_write_workflows, lane_write_runs, _, lane_write_lanes) = run_round(10_003);
    StoreScanCounts {
        workflow_runs,
        terminal_runs,
        cold_workflows,
        cold_runs,
        cold_lanes,
        warm_workflows,
        warm_runs,
        warm_lane_loads,
        warm_lanes,
        commit_workflows,
        commit_runs,
        commit_lanes,
        lane_write_workflows,
        lane_write_runs,
        lane_write_lanes,
    }
}

#[test]
#[allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "emits store-scan parse counts for --no-capture proof output"
)]
fn warm_fold_refresh_and_tick_parse_zero_store_records_and_lane_files() {
    const PRIVATE_HOME_ENV: &str = "RIMZ_TEST_STORE_SCAN_PARSE_CACHE_CHILD";
    if std::env::var_os(PRIVATE_HOME_ENV).is_none() {
        let env = crate::common::Env::new();
        let output = env
            .rimz_at(&std::env::current_exe().unwrap())
            .args([
                "--exact",
                "performance::parse_cache::warm_fold_refresh_and_tick_parse_zero_store_records_and_lane_files",
                "--nocapture",
            ])
            .env(PRIVATE_HOME_ENV, "1")
            .env("RIMZ_OAUTH_USAGE_OFFLINE", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        print!("{stdout}");
        eprint!("{stderr}");
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "the child must run exactly this test:\n{stdout}\n{stderr}",
        );
        return;
    }

    let home = std::path::PathBuf::from(std::env::var_os("RIMZ_HOME").unwrap());
    let small = measure_store_scan_size(&home, 8, 2, 12);
    let large = measure_store_scan_size(&home, 32, 8, 48);
    for counts in [&small, &large] {
        println!(
            "store-scans W={} R={}: cold=(wf={}, run={}, lanes={}) warm=(wf={}, run={}, lane_loads={}, lanes={}) after_commit=(wf={}, run={}, lanes={}) after_lane_write=(wf={}, run={}, lanes={})",
            counts.workflow_runs,
            counts.terminal_runs,
            counts.cold_workflows,
            counts.cold_runs,
            counts.cold_lanes,
            counts.warm_workflows,
            counts.warm_runs,
            counts.warm_lane_loads,
            counts.warm_lanes,
            counts.commit_workflows,
            counts.commit_runs,
            counts.commit_lanes,
            counts.lane_write_workflows,
            counts.lane_write_runs,
            counts.lane_write_lanes,
        );
    }
    for counts in [&small, &large] {
        assert!(
            counts.cold_workflows >= counts.workflow_runs,
            "cold round must read all {} workflow runs: {counts:?}",
            counts.workflow_runs
        );
        assert!(
            counts.cold_runs >= counts.terminal_runs,
            "cold round must read all {} terminal runs: {counts:?}",
            counts.terminal_runs
        );
        assert!(
            counts.cold_lanes >= 8,
            "cold round must parse all 8 seeded lane files: {counts:?}"
        );
        assert!(
            counts.warm_lane_loads >= 19,
            "warm round must reach all lane readers across fold, refresh, and CiSource: {counts:?}"
        );
        assert_eq!(
            counts.warm_workflows, 0,
            "warm round must parse zero workflow records: {counts:?}"
        );
        assert_eq!(
            counts.warm_runs, 0,
            "warm round must parse zero run records: {counts:?}"
        );
        assert_eq!(
            counts.warm_lanes, 0,
            "warm round must parse zero lane files: {counts:?}"
        );
        assert_eq!(
            counts.commit_workflows, 1,
            "round after one commit must reparse exactly that workflow record: {counts:?}"
        );
        assert_eq!(
            counts.commit_runs, 0,
            "round after one workflow commit must parse zero run records: {counts:?}"
        );
        assert_eq!(
            counts.commit_lanes, 0,
            "round after one workflow commit must parse zero lane files: {counts:?}"
        );
        assert_eq!(
            counts.lane_write_workflows, 0,
            "round after one lane write must parse zero workflow records: {counts:?}"
        );
        assert_eq!(
            counts.lane_write_runs, 0,
            "round after one lane write must parse zero run records: {counts:?}"
        );
        assert_eq!(
            counts.lane_write_lanes, 1,
            "round after one lane write must reparse exactly that lane file: {counts:?}"
        );
    }
}

#[test]
fn warm_timer_maintenance_decodes_unchanged_pr_state_zero_times() {
    let harness = crate::common::Harness::new();
    let runtime = &harness.runtime_paths;
    let pr_state_path = runtime.lane_path("pr-state.json");
    let now = jiff::Timestamp::from_second(10_000)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let mut last_message_sweep = None;

    let before_missing = lane_cache_read_counts().1;
    for _ in 0..2 {
        rimz::sidebar_pane::app::fire_timers(
            runtime,
            rimz::MuxName::Zellij,
            &now,
            &mut last_message_sweep,
        );
    }
    assert_eq!(
        lane_cache_read_counts().1 - before_missing,
        0,
        "missing pr-state.json must not decode"
    );

    rimz::disk::atomic::write_temp_then_rename_cache(
        &pr_state_path,
        &serde_json::json!({
            "path_repos": { "/tmp/wt": "org/repo" },
            "repos": { "org/repo": { "ok": true, "refreshed_at_ms": 1_000 } },
            "branch_ci": { "/tmp/wt": "passing" }
        }),
    )
    .unwrap();

    let before_cold = lane_cache_read_counts().1;
    rimz::sidebar_pane::app::fire_timers(
        runtime,
        rimz::MuxName::Zellij,
        &now,
        &mut last_message_sweep,
    );
    assert_eq!(
        lane_cache_read_counts().1 - before_cold,
        1,
        "first populated tick must decode pr-state.json once through the shared lane cache"
    );

    let before_warm = lane_cache_read_counts().1;
    let before_warm_parses = parse_cache_read_counts().1;
    for _ in 0..2 {
        rimz::sidebar_pane::app::fire_timers(
            runtime,
            rimz::MuxName::Zellij,
            &now,
            &mut last_message_sweep,
        );
    }
    assert_eq!(
        lane_cache_read_counts().1 - before_warm,
        0,
        "warm unchanged ticks must decode pr-state.json zero times"
    );
    assert_eq!(
        parse_cache_read_counts().1 - before_warm_parses,
        0,
        "warm unchanged ticks must trigger zero parse-cache decodes"
    );

    rimz::disk::atomic::write_temp_then_rename_cache(
        &pr_state_path,
        &serde_json::json!({
            "path_repos": { "/tmp/wt": "org/repo" },
            "repos": { "org/repo": { "ok": true, "refreshed_at_ms": 2_000 } },
            "branch_ci": { "/tmp/wt": "failing" }
        }),
    )
    .unwrap();

    let before_republish = lane_cache_read_counts().1;
    rimz::sidebar_pane::app::fire_timers(
        runtime,
        rimz::MuxName::Zellij,
        &now,
        &mut last_message_sweep,
    );
    assert_eq!(
        lane_cache_read_counts().1 - before_republish,
        1,
        "a new pr-state.json publication must decode once"
    );

    let before_post_warm = lane_cache_read_counts().1;
    rimz::sidebar_pane::app::fire_timers(
        runtime,
        rimz::MuxName::Zellij,
        &now,
        &mut last_message_sweep,
    );
    assert_eq!(
        lane_cache_read_counts().1 - before_post_warm,
        0,
        "subsequent unchanged tick after republish must decode zero times"
    );

    fs::remove_file(&pr_state_path).unwrap();
    let before_removed = lane_cache_read_counts().1;
    rimz::sidebar_pane::app::fire_timers(
        runtime,
        rimz::MuxName::Zellij,
        &now,
        &mut last_message_sweep,
    );
    assert_eq!(
        lane_cache_read_counts().1 - before_removed,
        0,
        "removed pr-state.json must read as empty without decoding"
    );
}
