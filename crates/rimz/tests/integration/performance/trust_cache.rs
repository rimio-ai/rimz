use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use rimz::sidebar::consumer::RollupCursor;
use rimz::sidebar::enrich::{FoldOpts, enrich_workspace};
use rimz::sidebar::produce::refresh_producer_caches;
use rimz::sidebar::refresh::ProducerRefreshState;
use rimz::testkit::{TrustCounts, clear_trust_cache, seed_trust_hotpath_repo, trust_read_counts};

fn format_counts(label: &str, counts: TrustCounts, wall: std::time::Duration) -> String {
    format!(
        "{label}: total_scans={} (project={} config={} workflow={} single={}) repo_file_reads={} hashes={} record_reads={} record_dir_scans={} privilege_extractions={} wall_us={}",
        counts.total_scans(),
        counts.project_scans,
        counts.config_scans,
        counts.workflow_scans,
        counts.single_scans,
        counts.repo_file_reads,
        counts.hashes,
        counts.record_reads,
        counts.record_dir_scans,
        counts.privilege_extractions,
        wall.as_micros(),
    )
}

#[test]
fn trust_hotpath_counts_baseline_and_warm_passes() {
    const PRIVATE_HOME_ENV: &str = "RIMZ_TEST_TRUST_HOTPATH_CHILD";
    if std::env::var_os(PRIVATE_HOME_ENV).is_none() {
        let env = crate::common::Env::new();
        let output = env
            .rimz_at(&std::env::current_exe().unwrap())
            .args([
                "--exact",
                "performance::trust_cache::trust_hotpath_counts_baseline_and_warm_passes",
                "--nocapture",
            ])
            .env(PRIVATE_HOME_ENV, "1")
            .env("RIMZ_OAUTH_USAGE_OFFLINE", "1")
            .env("RIMZ_BIN", env.rimz_bin())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = std::io::stderr().write_all(stderr.as_bytes());
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "child test failed:\n{stdout}\n{stderr}"
        );
        return;
    }

    let home = PathBuf::from(std::env::var_os("RIMZ_HOME").unwrap());
    let xdg_config = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap());
    let work = tempfile::Builder::new()
        .prefix("trust-perf-")
        .tempdir_in("/tmp")
        .unwrap();
    let project_root = work.path().join("repo");
    fs::create_dir_all(&project_root).unwrap();
    let item_count = seed_trust_hotpath_repo(&project_root, &home, &xdg_config.join("rimz"));
    assert_eq!(item_count, 24);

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
            agents: 1,
            panes: 1,
            ended_sessions: 0,
            orphan_contexts: 0,
        },
    )
    .unwrap();

    let mut cursor = RollupCursor::new();
    let mut refresh = ProducerRefreshState::default();
    let now = jiff::Timestamp::from_second(1_781_524_800)
        .unwrap()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC);

    let run_enrich = |cursor: &mut RollupCursor| {
        let base = rimz::sidebar::consumer::rollup_snapshot(paths, cursor).unwrap();
        let open_store = rimz::Store::open_existing(paths.clone(), runtime.clone());
        enrich_workspace(
            base,
            Some(&frame),
            paths,
            runtime,
            open_store.as_ref(),
            FoldOpts {
                producing: false,
                fresh_roots: None,
                config: None,
                lanes: None,
                agent_projection: Default::default(),
            },
            &rimz::diag::DiagSink::disabled(),
        )
    };

    clear_trust_cache();
    let t0 = Instant::now();
    let c0 = trust_read_counts();
    let workspace_1 = run_enrich(&mut cursor);
    let enrich_cold = trust_read_counts().delta(c0);
    let enrich_cold_wall = t0.elapsed();

    let t0 = Instant::now();
    let c0 = trust_read_counts();
    let _workspace_2 = run_enrich(&mut cursor);
    let enrich_warm = trust_read_counts().delta(c0);
    let enrich_warm_wall = t0.elapsed();

    clear_trust_cache();
    let t0 = Instant::now();
    let c0 = trust_read_counts();
    refresh_producer_caches(
        workspace_1,
        Some(&frame),
        paths,
        runtime,
        &rimz::diag::DiagSink::disabled(),
        &mut refresh,
    )
    .unwrap();
    let heavy_cold = trust_read_counts().delta(c0);
    let heavy_cold_wall = t0.elapsed();

    let workspace_for_warm = run_enrich(&mut cursor);
    let t0 = Instant::now();
    let c0 = trust_read_counts();
    refresh_producer_caches(
        workspace_for_warm,
        Some(&frame),
        paths,
        runtime,
        &rimz::diag::DiagSink::disabled(),
        &mut refresh,
    )
    .unwrap();
    let heavy_warm = trust_read_counts().delta(c0);
    let heavy_warm_wall = t0.elapsed();

    let ci_source = rimz::harness::when::CiSource::read(runtime);
    clear_trust_cache();
    let t0 = Instant::now();
    let c0 = trust_read_counts();
    rimz::harness::schedule::fire::fire_due_tasks(
        runtime,
        Some(&project_root),
        &now,
        rimz::harness::schedule::fire::LoopRunHost::Detached,
        Some(&ci_source),
    );
    let fire_cold = trust_read_counts().delta(c0);
    let fire_cold_wall = t0.elapsed();

    let t0 = Instant::now();
    let c0 = trust_read_counts();
    rimz::harness::schedule::fire::fire_due_tasks(
        runtime,
        Some(&project_root),
        &now,
        rimz::harness::schedule::fire::LoopRunHost::Detached,
        Some(&ci_source),
    );
    let fire_warm = trust_read_counts().delta(c0);
    let fire_warm_wall = t0.elapsed();

    let run_closed_loop_tick_steps = || {
        let discovered = rimz::harness::schedule::catalog::discover_task_roots(false).unwrap();
        assert!(discovered.granted_project_roots.contains(&project_root));
        assert!(discovered.active_roots.contains(&project_root));
        for root in discovered
            .active_roots
            .union(&discovered.granted_project_roots)
        {
            if discovered.granted_project_roots.contains(root) {
                let failures = rimz::config::effective::project_task_failures(root, &home);
                assert!(
                    failures.load_error.is_none(),
                    "unexpected load error: {:?}",
                    failures.load_error
                );
                assert!(
                    failures.refused_rows.is_empty(),
                    "unexpected refused rows: {:?}",
                    failures.refused_rows
                );
            }
            if discovered.active_roots.contains(root) {
                rimz::harness::schedule::fire::fire_due_tasks(
                    runtime,
                    Some(root),
                    &now,
                    rimz::harness::schedule::fire::LoopRunHost::IsolatedProcessGroup,
                    None,
                );
            }
        }
    };

    clear_trust_cache();
    let t0 = Instant::now();
    let c0 = trust_read_counts();
    run_closed_loop_tick_steps();
    let tick_inproc_1 = trust_read_counts().delta(c0);
    let tick_inproc_1_wall = t0.elapsed();

    clear_trust_cache();
    let t0 = Instant::now();
    let c0 = trust_read_counts();
    run_closed_loop_tick_steps();
    let tick_inproc_2 = trust_read_counts().delta(c0);
    let tick_inproc_2_wall = t0.elapsed();

    let rimz_bin = PathBuf::from(std::env::var_os("RIMZ_BIN").unwrap());
    let t0 = Instant::now();
    let output = std::process::Command::new(&rimz_bin)
        .args(["loop", "tick"])
        .env_remove("INVOCATION_ID")
        .output()
        .unwrap();
    let tick_proc_1_wall = t0.elapsed();
    assert!(
        output.status.success(),
        "rimz loop tick failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let t0 = Instant::now();
    let output2 = std::process::Command::new(&rimz_bin)
        .args(["loop", "tick"])
        .env_remove("INVOCATION_ID")
        .output()
        .unwrap();
    let tick_proc_2_wall = t0.elapsed();
    assert!(
        output2.status.success(),
        "second rimz loop tick failed: {}",
        String::from_utf8_lossy(&output2.stderr)
    );

    let mut err = std::io::stderr().lock();
    let _ = writeln!(
        err,
        "{}",
        format_counts("enrich_pass_1", enrich_cold, enrich_cold_wall)
    );
    let _ = writeln!(
        err,
        "{}",
        format_counts("enrich_pass_2", enrich_warm, enrich_warm_wall)
    );
    let _ = writeln!(
        err,
        "{}",
        format_counts("heavy_pass_1", heavy_cold, heavy_cold_wall)
    );
    let _ = writeln!(
        err,
        "{}",
        format_counts("heavy_pass_2", heavy_warm, heavy_warm_wall)
    );
    let _ = writeln!(
        err,
        "{}",
        format_counts("fire_timers_pass_1", fire_cold, fire_cold_wall)
    );
    let _ = writeln!(
        err,
        "{}",
        format_counts("fire_timers_pass_2", fire_warm, fire_warm_wall)
    );
    let _ = writeln!(
        err,
        "{}",
        format_counts("loop_tick_inproc_1", tick_inproc_1, tick_inproc_1_wall)
    );
    let _ = writeln!(
        err,
        "{}",
        format_counts("loop_tick_inproc_2", tick_inproc_2, tick_inproc_2_wall)
    );
    let _ = writeln!(
        err,
        "loop_tick_subprocess_1: wall_us={}",
        tick_proc_1_wall.as_micros()
    );
    let _ = writeln!(
        err,
        "loop_tick_subprocess_2: wall_us={}",
        tick_proc_2_wall.as_micros()
    );
    drop(err);

    assert_eq!(enrich_cold.privilege_extractions, 0);
    assert_eq!(heavy_cold.privilege_extractions, 0);
    assert_eq!(fire_cold.privilege_extractions, 0);
    assert_eq!(tick_inproc_1.privilege_extractions, 0);

    assert_eq!(
        enrich_cold.hashes, 1,
        "enrich cold should hash only account items"
    );
    assert_eq!(
        enrich_cold.record_reads, 1,
        "enrich cold should read only account records"
    );
    assert_eq!(enrich_cold.record_dir_scans, 0);

    assert_eq!(
        enrich_warm.repo_file_reads, 0,
        "enrich warm must not re-read repo files"
    );
    assert_eq!(enrich_warm.hashes, 0, "enrich warm must not re-hash");
    assert_eq!(
        enrich_warm.record_reads, 0,
        "enrich warm must not re-read trust records"
    );
    assert_eq!(enrich_warm.record_dir_scans, 0);

    assert_eq!(
        heavy_cold.repo_file_reads, 25,
        "heavy cold should read each repo file once across passes"
    );
    assert_eq!(
        heavy_cold.hashes, 36,
        "heavy cold should hash each item once across passes"
    );
    assert_eq!(
        heavy_cold.record_reads, 24,
        "heavy cold should read each record once across passes"
    );
    assert_eq!(heavy_cold.record_dir_scans, 0);

    assert_eq!(
        heavy_warm.repo_file_reads, 0,
        "heavy warm must not re-read repo files"
    );
    assert_eq!(heavy_warm.hashes, 0, "heavy warm must not re-hash");
    assert_eq!(
        heavy_warm.record_reads, 0,
        "heavy warm must not re-read trust records"
    );
    assert_eq!(heavy_warm.record_dir_scans, 0);

    assert_eq!(
        fire_warm.repo_file_reads, 0,
        "fire_timers warm must not re-read repo files"
    );
    assert_eq!(fire_warm.hashes, 0, "fire_timers warm must not re-hash");
    assert_eq!(
        fire_warm.record_reads, 0,
        "fire_timers warm must not re-read trust records"
    );
    assert_eq!(fire_warm.record_dir_scans, 0);

    assert_eq!(
        tick_inproc_1.repo_file_reads, 25,
        "closed loop tick should read each repo file at most once"
    );
    assert_eq!(
        tick_inproc_1.hashes, 36,
        "closed loop tick should hash each item at most once"
    );
    assert_eq!(
        tick_inproc_1.record_reads, 24,
        "closed loop tick should read each record at most once"
    );
    assert_eq!(tick_inproc_1.record_dir_scans, 0);
}
