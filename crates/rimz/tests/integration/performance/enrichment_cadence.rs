//! The enrichment cadence gates, end to end (docs/internals/performance.md,
//! the 2026-06 enrichment cadence pass): each producer enrichment runs on its
//! own TTL'd clock, gated by a persisted stamp, so a produce inside every
//! window does stamp reads only — no git forks, no transcript IO. Reuses the
//! diff-stats [`Fixture`]: a real on-disk worktree pane, the `git-trace` shim
//! on PATH counting true cross-process forks.
//!
//! The `/proc` metrics gate has no witness here by design: the
//! `RIMZ_TEST_PANE_LIST` seam deliberately bypasses the shared pane cache and
//! its produce arm, where `enrich_pane_metrics` lives. Its skip/due behaviour
//! is pinned by the unit gates in `sidebar::produce::metrics::tests`
//! (`metric*`).

use rimz::sidebar::consumer::RollupCursor;
use rimz::sidebar::refresh::git_stats::DiffStatsCache;
use rimz::store::snapshot::SidebarProviderPanel;
use rimz::utils::time::unix_now_ms;

use super::sidebar_diff_stats::Fixture;

/// `git worktree list` runs once per `WORKTREE_ROOTS_TTL`, except that a
/// session boundary — a produce carrying the `--min-pane-cache-ms` freshness
/// floor — refuses the cached enumeration even inside the TTL, so a brand-new
/// checkout groups correctly on its first agent's first snapshot. The fork
/// under witness is the repo room's enumeration, so the room root must be a
/// repo: a bare root records as a directory room, whose enumeration forks no
/// git (pinned by `directory_room_without_git_backed_rows_forks_no_git`).
#[test]
fn worktree_roots_reenumerate_on_session_boundary_only() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    if !fixture.init_repo_room() {
        crate::common::skip("git init failed");
        return;
    }
    // The enumeration runs only for a recorded workspace (the snapshot's
    // `project_root` feeds it), and the record carries the root class.
    fixture.env.record(&fixture.env.project_root);

    let cold = fixture.run_snapshot();
    assert!(
        cold.status.success(),
        "cold snapshot failed:\n{}",
        String::from_utf8_lossy(&cold.stderr),
    );
    assert_eq!(
        fixture.git_forks("worktree\tlist"),
        1,
        "the cold produce enumerates once:\n{}",
        fixture.git_log_contents(),
    );

    let warm = fixture.run_snapshot();
    assert!(warm.status.success());
    assert_eq!(
        fixture.git_forks("worktree\tlist"),
        1,
        "within WORKTREE_ROOTS_TTL the enumeration serves from cache:\n{}",
        fixture.git_log_contents(),
    );

    // The session boundary: the renderer demands caches at least this young.
    let mut boundary = fixture.snapshot_command();
    boundary
        .arg("--min-pane-cache-ms")
        .arg(unix_now_ms().to_string());
    let output = boundary.output().expect("spawn boundary snapshot");
    assert!(
        output.status.success(),
        "boundary snapshot failed:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(
        fixture.git_forks("worktree\tlist"),
        2,
        "the freshness floor refuses the cached enumeration and re-runs it:\n{}",
        fixture.git_log_contents(),
    );
}

/// The fixture seam's isolation contract: a produce driven by
/// `RIMZ_TEST_PANE_LIST` short-circuits before the shared pane cache, so a
/// deterministic test can neither poison nor read it. The short-circuit lives
/// at the library entry (`rimz::sidebar::produce::produce_workspace_snapshot` resolves
/// the fixture itself), so the CLI delegate and the in-process fetch worker
/// honor it identically.
#[test]
fn fixture_produce_never_touches_the_shared_pane_cache() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    let cold = fixture.run_snapshot();
    assert!(
        cold.status.success(),
        "fixture snapshot failed:\n{}",
        String::from_utf8_lossy(&cold.stderr),
    );
    assert!(
        !fixture.env.runtime_paths().pane_frame_path().exists(),
        "a fixture-driven produce must not write the shared pane cache"
    );
}

#[test]
fn cache_refresher_publishes_diff_stats_project_matches_refresh() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    fixture.register_pane_agents();
    let _store = fixture.env.store();
    let session = fixture.publish_pane_frame();
    let state = fixture.env.state_path_for(&fixture.env.project_root);
    let runtime = fixture.env.runtime_paths();
    rimz::agents::spending::write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &rimz::agents::spending::ProviderSpendingCache {
            refreshed_at_ms: unix_now_ms(),
            day_cutoff_secs: rimz::agents::spending::local_day_start_secs(
                unix_now_ms() / 1000,
                None,
            )
            .unwrap(),
            month_cutoff_secs: rimz::agents::spending::utc_month_start_secs(unix_now_ms() / 1000)
                .unwrap(),
            timezone: "UTC".into(),
            chart: rimz::agents::spending::ChartSpend {
                today: (unix_now_ms() / 86_400_000) as i64,
                ..Default::default()
            },
            spending: rimz::agents::spending::Spending::default(),
            ..Default::default()
        },
    );

    let frame: rimz::sidebar::frame::PaneFrame =
        serde_json::from_slice(&std::fs::read(runtime.pane_frame_path()).unwrap()).unwrap();
    let mut cursor = RollupCursor::new();
    let mut refresh_state = rimz::sidebar::refresh::ProducerRefreshState::default();
    rimz::sidebar::produce::refresh_producer_caches(
        super::workspace_for_refresh(&mut cursor, &state, &runtime, &frame),
        Some(&frame),
        &state,
        &runtime,
        &rimz::diag::DiagSink::disabled(),
        &mut refresh_state,
    )
    .expect("refresh producer caches");

    let provider_path = runtime.shared_provider_spending_path();
    let accounts_path = runtime.shared_accounts_path();
    let diff_stats_path = runtime.diff_stats_path();
    let diff_stats =
        serde_json::from_slice::<DiffStatsCache>(&std::fs::read(&diff_stats_path).unwrap())
            .unwrap();
    assert!(
        !diff_stats.entries.is_empty(),
        "refresher publishes diff stats for the live worktree"
    );

    // Coverage CI can spend more than SPENDING_TTL in the first refresh while
    // git/projection fixtures run under instrumentation. Restamp the provider
    // cache immediately before the TTL assertion so this test measures the
    // second refresh gate, not the first refresh's wall-clock duration.
    rimz::agents::spending::write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &rimz::agents::spending::ProviderSpendingCache {
            refreshed_at_ms: unix_now_ms(),
            day_cutoff_secs: rimz::agents::spending::local_day_start_secs(
                unix_now_ms() / 1000,
                None,
            )
            .unwrap(),
            month_cutoff_secs: rimz::agents::spending::utc_month_start_secs(unix_now_ms() / 1000)
                .unwrap(),
            timezone: "UTC".into(),
            chart: rimz::agents::spending::ChartSpend {
                today: (unix_now_ms() / 86_400_000) as i64,
                ..Default::default()
            },
            spending: rimz::agents::spending::Spending::default(),
            ..Default::default()
        },
    );

    let provider_bytes = std::fs::read(&provider_path).expect("provider cache");
    let accounts_bytes = std::fs::read(&accounts_path).expect("accounts cache");
    let diff_stats_bytes = std::fs::read(&diff_stats_path).expect("diff stats cache");
    rimz::sidebar::produce::refresh_producer_caches(
        super::workspace_for_refresh(&mut cursor, &state, &runtime, &frame),
        Some(&frame),
        &state,
        &runtime,
        &rimz::diag::DiagSink::disabled(),
        &mut refresh_state,
    )
    .expect("second refresh");
    assert_eq!(
        std::fs::read(&provider_path).expect("provider cache"),
        provider_bytes,
        "provider spending TTL serves the second refresh without re-publishing"
    );
    assert_eq!(
        std::fs::read(&accounts_path).expect("accounts cache"),
        accounts_bytes,
        "accounts TTL serves the second refresh without re-publishing"
    );
    assert_eq!(
        std::fs::read(&diff_stats_path).expect("diff stats cache"),
        diff_stats_bytes,
        "diff-stats TTL serves the second refresh without re-publishing"
    );

    // The seeded produce reuses the published frame only within EVENT_PANE_TTL
    // of its publish, and two refreshes under gate load can outlast that, after
    // which the produce reads a multiplexer this fixture never started.
    // Republish the frame so this test measures the produce, not the
    // refreshes' wall-clock duration.
    fixture.publish_pane_frame();
    let project_opts = rimz::sidebar::produce::ProduceOptions {
        mux: rimz::MuxName::Zellij,
        session_name: session.clone(),
        exclude: None,
        min_pane_cache_ms: None,
        min_roots_cache_ms: None,
        min_topology_produced_at_ms: None,
        hibernated_panes: Default::default(),
        agent_panes: Default::default(),
        diag: rimz::diag::DiagSink::disabled(),
    };
    let project = rimz::sidebar::produce::produce_snapshot(
        &mut RollupCursor::new(),
        &state,
        &runtime,
        &project_opts,
        &mut rimz::sidebar::produce::SnapshotProducer::seeded(&runtime, &session),
    )
    .expect("project produce");
    let panes = frame
        .to_pane_refs()
        .into_iter()
        .enumerate()
        .map(|(id, pane)| {
            serde_json::json!({
                "id": id,
                "tab_position": 0,
                "pane_command": pane.command,
                "pane_cwd": pane.cwd,
            })
        })
        .collect::<Vec<_>>();
    std::fs::write(
        runtime.lane_path("pane-topology.json"),
        serde_json::to_vec(&serde_json::json!({
            "session_name": session,
            "produced_at_ms": unix_now_ms(),
            "panes": panes,
        }))
        .unwrap(),
    )
    .unwrap();
    let refresh = rimz::sidebar::produce::produce_snapshot_with_refresh(
        &mut RollupCursor::new(),
        &state,
        &runtime,
        &rimz::sidebar::produce::InspectOptions {
            target: Some((project_opts.mux, project_opts.session_name.clone())),
            exclude: None,
            min_pane_cache_ms: None,
        },
    )
    .expect("refresh produce");

    assert_eq!(project.value_tally, refresh.value_tally);
    assert_eq!(project.workspace_value_tally, refresh.workspace_value_tally);
    assert_eq!(project.providers, refresh.providers);
    assert_eq!(project.worktree_groups.len(), refresh.worktree_groups.len());
    for (project_group, refresh_group) in project
        .worktree_groups
        .iter()
        .zip(refresh.worktree_groups.iter())
    {
        assert_eq!(project_group.key, refresh_group.key);
        assert_eq!(project_group.diff_added, refresh_group.diff_added);
        assert_eq!(project_group.diff_removed, refresh_group.diff_removed);
        assert_eq!(project_group.commits_ahead, refresh_group.commits_ahead);
        assert_eq!(project_group.commits_behind, refresh_group.commits_behind);
        assert_eq!(project_group.trunk, refresh_group.trunk);
        assert_eq!(project_group.clean, refresh_group.clean);
        assert_eq!(project_group.landed, refresh_group.landed);
    }

    let frameless = rimz::sidebar::produce::produce_snapshot_with_refresh(
        &mut RollupCursor::new(),
        &state,
        &runtime,
        &rimz::sidebar::produce::InspectOptions {
            target: None,
            exclude: None,
            min_pane_cache_ms: None,
        },
    )
    .expect("frameless refresh produce");
    // A frameless produce sees no panes, so it counts no on-screen sessions.
    let off_screen = |providers: &[SidebarProviderPanel]| {
        providers
            .iter()
            .map(|panel| SidebarProviderPanel {
                active_sessions: 0,
                ..panel.clone()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        off_screen(&frameless.providers),
        off_screen(&refresh.providers)
    );
    assert_eq!(frameless.project_root, refresh.project_root);
}

/// A directory room does not enumerate child repos. The fixture's bare room root
/// records as a directory room; its process pane lives inside a child checkout,
/// but no git-backed agent row reports a branch, so the produce forks no git.
#[test]
fn directory_room_without_git_backed_rows_forks_no_git() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    fixture.env.record(&fixture.env.project_root);

    let cold = fixture.run_snapshot();
    assert!(
        cold.status.success(),
        "cold snapshot failed:\n{}",
        String::from_utf8_lossy(&cold.stderr),
    );
    assert_eq!(
        fixture.git_forks("worktree\tlist"),
        0,
        "a directory room never runs `git worktree list`:\n{}",
        fixture.git_log_contents(),
    );
    assert_eq!(
        fixture.git_forks("rev-parse"),
        0,
        "no git-backed row means no diff-stats probes:\n{}",
        cadence_debug(&fixture, &cold.stdout),
    );
}

/// The principle-5 regression net: an idle room's produce performs no
/// enrichment IO. The worktree group here holds only a process row (bash), so
/// it is cold by definition; its diff-stats stamp is backdated to
/// hot-stale-but-idle-fresh, which the pre-tiering flat 5s TTL would have
/// re-forked — zero new git forks is the activity tiering working end to end.
/// The spending stamp proves its gate the same way: a byte-equal published
/// cache across the produce.
#[test]
fn idle_room_produce_runs_no_enrichment_io() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    fixture.register_pane_agents();

    let cold = fixture.run_snapshot();
    assert!(
        cold.status.success(),
        "cold snapshot failed:\n{}",
        String::from_utf8_lossy(&cold.stderr),
    );

    let runtime = fixture.env.runtime_paths();
    let now_ms = unix_now_ms();

    // Backdate the per-worktree git stamps into the tier gap: stale under
    // DIFF_STATS_TTL (5s), fresh under DIFF_STATS_IDLE_TTL (5 min).
    let diff_stats_path = runtime.diff_stats_path();
    let mut diff_stats =
        serde_json::from_slice::<DiffStatsCache>(&std::fs::read(&diff_stats_path).unwrap())
            .unwrap();
    assert!(
        !diff_stats.entries.is_empty(),
        "the cold produce cached the worktree's git facts:\n{}",
        cadence_debug(&fixture, &cold.stdout),
    );
    for entry in diff_stats.entries.values_mut() {
        entry.refreshed_at_ms = now_ms - 10_000;
    }
    std::fs::write(
        &diff_stats_path,
        serde_json::to_vec(&diff_stats).expect("serialize diff stats"),
    )
    .expect("backdate diff stats");

    // The cold produce stamped the (empty-fleet) spending publish; hold it.
    let spending_path = runtime.shared_provider_spending_path();
    let spending_bytes = std::fs::read(&spending_path)
        .expect("the cold produce publishes a stamped provider-spending cache");

    let forks_before = fixture.git_log_len();

    let idle = fixture.run_snapshot();
    assert!(
        idle.status.success(),
        "idle snapshot failed:\n{}",
        String::from_utf8_lossy(&idle.stderr),
    );

    assert_eq!(
        fixture.git_log_len(),
        forks_before,
        "an idle room's produce forks zero git — the idle tier holds where the \
         flat 5s TTL would have re-forked:\n{}",
        fixture.git_log_contents(),
    );
    assert_eq!(
        std::fs::read(&spending_path).expect("provider-spending cache"),
        spending_bytes,
        "the spending gate serves the published walk without re-stamping"
    );
}

#[test]
fn fresh_spending_cache_refresher_does_not_start_spending_service() {
    let Some(fixture) = Fixture::new() else {
        return;
    };
    fixture.env.record(&fixture.env.project_root);
    fixture.register_pane_agents();
    let _store = fixture.env.store();
    fixture.publish_pane_frame();
    let state = fixture.env.state_path_for(&fixture.env.project_root);
    let runtime = fixture.env.runtime_paths();
    let frame: rimz::sidebar::frame::PaneFrame =
        serde_json::from_slice(&std::fs::read(runtime.pane_frame_path()).unwrap()).unwrap();
    let mut cursor = RollupCursor::new();
    let workspace = super::workspace_for_refresh(&mut cursor, &state, &runtime, &frame);
    let base = rimz::sidebar::enrich::project_local(workspace.clone(), Some(&frame), None);
    let scope = rimz::agents::spending::SpendScope::for_workspace(
        base.project_root.as_deref(),
        &base.worktree_roots,
        base.worktree_home.as_deref(),
    );
    assert!(
        !scope.is_empty(),
        "fixture room must carry a spending scope"
    );
    let scope_hash = scope.hash();

    let now_ms = unix_now_ms();
    let now_secs = now_ms / 1_000;
    let zone = ["Etc/GMT+8", "UTC", "Etc/GMT-8"]
        .into_iter()
        .find(|zone| {
            rimz::agents::spending::local_day_start_secs(now_secs, Some(zone))
                .is_some_and(|start| ((4 * 3_600)..=(20 * 3_600)).contains(&(now_secs - start)))
        })
        .expect("one 8h-spaced fixed zone is at least 4h from local midnight");
    let day_cutoff_secs =
        rimz::agents::spending::local_day_start_secs(now_secs, Some(zone)).unwrap();
    let today = rimz::agents::spending::local_day_index(now_secs, Some(zone)).unwrap();
    rimz::agents::spending::write_provider_spending_cache(
        &runtime.shared_provider_spending_path(),
        &rimz::agents::spending::ProviderSpendingCache {
            refreshed_at_ms: now_ms,
            day_cutoff_secs,
            month_cutoff_secs: rimz::agents::spending::utc_month_start_secs(now_secs).unwrap(),
            timezone: zone.into(),
            chart: rimz::agents::spending::ChartSpend {
                today,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let mut ws_cache = rimz::agents::spending::WorkspaceSpendingCache {
        refreshed_at_ms: now_ms,
        scope_hash: scope_hash.clone(),
        ..Default::default()
    };
    ws_cache.tally.year.usd = 9.5;
    rimz::agents::spending::write_workspace_spending_cache(
        &runtime.workspace_spending_path(&scope_hash),
        &ws_cache,
    );

    let provider_before = std::fs::read(runtime.shared_provider_spending_path()).unwrap();
    let workspace_before = std::fs::read(runtime.workspace_spending_path(&scope_hash)).unwrap();
    let mut refresh_state = rimz::sidebar::refresh::ProducerRefreshState::default();
    rimz::sidebar::produce::refresh_producer_caches(
        workspace,
        Some(&frame),
        &state,
        &runtime,
        &rimz::diag::DiagSink::disabled(),
        &mut refresh_state,
    )
    .expect("refresh producer caches");

    assert_eq!(
        std::fs::read(runtime.shared_provider_spending_path()).unwrap(),
        provider_before,
        "fresh provider publication stays byte-equal"
    );
    assert_eq!(
        std::fs::read(runtime.workspace_spending_path(&scope_hash)).unwrap(),
        workspace_before,
        "fresh workspace publication stays byte-equal"
    );
    let shared_entries: Vec<_> = std::fs::read_dir(&runtime.shared_root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !shared_entries
            .iter()
            .any(|name| name.starts_with("spending.v")),
        "refresher with fresh publications must not elect or touch the spending service: {shared_entries:?}"
    );
}

fn cadence_debug(fixture: &Fixture, stdout: &[u8]) -> String {
    let worktree = fixture.env.project_root.join("worktree");
    let worktree_git = worktree.join(".git");
    let groups = serde_json::from_slice::<serde_json::Value>(stdout)
        .ok()
        .and_then(|snapshot| serde_json::to_string_pretty(&snapshot["worktree_groups"]).ok())
        .unwrap_or_else(|| String::from("<snapshot json unavailable>"));
    let entries = std::fs::read_dir(&fixture.env.project_root)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| {
                    let path = entry.path();
                    let git = path.join(".git");
                    format!(
                        "{} dir={} git_exists={} git_dir={}",
                        path.display(),
                        path.is_dir(),
                        git.exists(),
                        git.is_dir()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_else(|err| format!("<read_dir failed: {err}>"));
    let diff_stats = std::fs::read_to_string(fixture.env.runtime_paths().diff_stats_path())
        .unwrap_or_else(|err| format!("<diff-stats unavailable: {err}>"));
    format!(
        "project_root: {}\nworktree: {} exists={} dir={}\nworktree_git: {} exists={} dir={}\nproject entries:\n{}\nworktree_groups:\n{}\ndiff-stats.json:\n{}\ngit trace:\n{}",
        fixture.env.project_root.display(),
        worktree.display(),
        worktree.exists(),
        worktree.is_dir(),
        worktree_git.display(),
        worktree_git.exists(),
        worktree_git.is_dir(),
        entries,
        groups,
        diff_stats,
        fixture.git_log_contents()
    )
}
