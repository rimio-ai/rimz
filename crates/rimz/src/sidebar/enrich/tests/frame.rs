//! What the live pane frame contributes to the fold: the link-health sidecar,
//! viewed panes, and the presence verdict `project_local` classifies.

use super::*;

#[test]
fn link_stats_freshness_ages_from_fresh_through_stale_to_expired() {
    // One sidecar sampled at 1_000, read back at three ages.
    for (now_ms, expected) in [
        (
            1_500,
            Some(crate::store::snapshot::SidebarLinkFreshness::Fresh),
        ),
        (
            12_000,
            Some(crate::store::snapshot::SidebarLinkFreshness::Stale),
        ),
        (122_001, None),
    ] {
        let (_dir, runtime, mut snapshot) = runtime();
        let file = LinkStatsFile::new(1_000, "client".to_owned(), stats(Some(230), 4));
        atomic::write_temp_then_rename_cache(&crate::remote::link::stats_path(&runtime), &file)
            .unwrap();

        fold_link_stats(&mut snapshot, &runtime, || now_ms);

        let Some(freshness) = expected else {
            assert!(
                snapshot.link.is_none(),
                "expired stats disappear at {now_ms}"
            );
            continue;
        };
        let link = snapshot.link.expect("link badge");
        assert_eq!(link.freshness, freshness, "at {now_ms}");
        assert_eq!(link.rtt_ms, Some(230));
        assert_eq!(link.miss_pct, 4);
        assert_eq!(link.tier, LinkTier::Degraded);
        assert_eq!(link.sampled_at_ms, 1_000);
    }
}

#[test]
fn corrupt_or_wrong_version_stats_disappear() {
    let (_dir, runtime, mut snapshot) = runtime();
    let path = crate::remote::link::stats_path(&runtime);

    atomic::write_bytes_atomically(&path, b"not json").unwrap();
    fold_link_stats(&mut snapshot, &runtime, || 1_000);
    assert!(snapshot.link.is_none(), "unparseable sidecar");

    let mut file = LinkStatsFile::new(1_000, "client".to_owned(), stats(Some(42), 0));
    file.v = "rimz.link.v0".to_owned();
    atomic::write_temp_then_rename_cache(&path, &file).unwrap();
    fold_link_stats(&mut snapshot, &runtime, || 1_000);
    assert!(snapshot.link.is_none(), "wrong schema version");
}

#[test]
fn a_live_upload_lane_sets_the_row_and_an_expired_one_clears_it() {
    use crate::remote::upload::UploadLane;
    use crate::store::snapshot::SidebarUpload;
    let running = UploadLane::running("t".to_owned(), 3, 9, 1_000);
    let failed = UploadLane::failed("t".to_owned(), 9, "disk full".to_owned(), 1_000);
    for (lane, now_ms, expected) in [
        (
            &running,
            11_000,
            Some(SidebarUpload::Running {
                received: 3,
                total: 9,
            }),
        ),
        (&running, 11_001, None),
        (
            &failed,
            9_000,
            Some(SidebarUpload::Failed {
                reason: "disk full".to_owned(),
            }),
        ),
        (&failed, 9_001, None),
    ] {
        let (_dir, runtime, mut snapshot) = runtime();
        snapshot.upload = Some(SidebarUpload::Running {
            received: 0,
            total: 1,
        });
        atomic::write_temp_then_rename_cache(&crate::remote::upload::lane_path(&runtime), lane)
            .unwrap();
        fold_upload(&mut snapshot, &runtime, || now_ms);
        assert_eq!(snapshot.upload, expected, "{:?} at {now_ms}", lane.state);
    }
}

#[test]
fn a_missing_corrupt_or_unknown_version_upload_lane_clears_the_row() {
    let (_dir, runtime, mut snapshot) = runtime();
    let path = crate::remote::upload::lane_path(&runtime);
    let shown = Some(crate::store::snapshot::SidebarUpload::Running {
        received: 0,
        total: 1,
    });

    snapshot.upload = shown.clone();
    fold_upload(&mut snapshot, &runtime, || 1_000);
    assert_eq!(snapshot.upload, None, "no lane file");

    atomic::write_bytes_atomically(&path, b"not json").unwrap();
    snapshot.upload = shown.clone();
    fold_upload(&mut snapshot, &runtime, || 1_000);
    assert_eq!(snapshot.upload, None, "unparseable lane");

    let mut lane = crate::remote::upload::UploadLane::running("t".to_owned(), 0, 1, 1_000);
    lane.v = "rimz.upload-lane.v0".to_owned();
    atomic::write_temp_then_rename_cache(&path, &lane).unwrap();
    snapshot.upload = shown;
    fold_upload(&mut snapshot, &runtime, || 1_000);
    assert_eq!(snapshot.upload, None, "wrong schema version");
}

#[test]
fn future_stamped_link_stats_and_upload_lane_clear_snapshot() {
    use crate::remote::upload::UploadLane;
    use crate::store::snapshot::SidebarUpload;

    let (_dir, runtime, mut snapshot) = runtime();
    let link_file = LinkStatsFile::new(10_000, "client".to_owned(), stats(Some(42), 0));
    atomic::write_temp_then_rename_cache(&crate::remote::link::stats_path(&runtime), &link_file)
        .unwrap();
    snapshot.link = Some(SidebarLinkHealth {
        rtt_ms: Some(42),
        miss_pct: 0,
        tier: LinkTier::Good,
        freshness: SidebarLinkFreshness::Fresh,
        sampled_at_ms: 9_000,
    });
    fold_link_stats(&mut snapshot, &runtime, || 9_999);
    assert!(
        snapshot.link.is_none(),
        "future-stamped link stats must clear the badge"
    );

    for lane in [
        UploadLane::running("t".to_owned(), 1, 2, 10_000),
        UploadLane::failed("t".to_owned(), 2, "disk full".to_owned(), 10_000),
    ] {
        snapshot.upload = Some(SidebarUpload::Running {
            received: 0,
            total: 1,
        });
        atomic::write_temp_then_rename_cache(&crate::remote::upload::lane_path(&runtime), &lane)
            .unwrap();
        fold_upload(&mut snapshot, &runtime, || 9_999);
        assert_eq!(
            snapshot.upload, None,
            "future-stamped {:?} upload lane must clear the row",
            lane.state
        );
    }
}

#[test]
fn frame_fold_carries_viewed_panes_onto_snapshot() {
    let (_dir, runtime, snapshot) = runtime();
    let pane_id = crate::ids::PaneId::from_parts(crate::ids::MuxName::Zellij, "terminal_1");
    let frame = crate::sidebar::frame::PaneFrame {
        produced_at_ms: 1_000,
        observed_at_ms: 1_000,
        topology_stamp_ms: None,
        build: None,
        session_name: "rimz-test".to_owned(),
        tabs: Vec::new(),
        carried_panes: Vec::new(),
        viewed_panes: vec![pane_id.clone()],
        client_views: Vec::new(),
        client_modes: vec![crate::pane::ClientRoomMode {
            client_id: crate::ids::MuxClientId::Zellij(1),
            mode: crate::pane::RoomMode::Prefix,
        }],
        unrouted_clients: Vec::new(),
        focused_pane: Some(pane_id.clone()),
        focus_origin: Default::default(),
        client_view_fresh: false,
        client_sample_withheld: false,
        client_view_at_ms: None,
        presence_views_at_ms: None,
        presence: None,
    };

    let snapshot = fold_cached(snapshot, Some(&frame), &runtime);

    assert_eq!(snapshot.viewed_panes, vec![pane_id]);
    assert_eq!(snapshot.client_modes, frame.client_modes);
    assert_eq!(
        snapshot.focused_pane,
        snapshot.viewed_panes.first().cloned()
    );
}

#[test]
fn frame_fold_carries_presence_onto_snapshot() {
    let (_dir, runtime, snapshot) = runtime();
    let mut frame = crate::sidebar::frame::assemble_frame(Vec::new(), 1_000, "rimz-test");
    frame.presence = Some(crate::store::snapshot::PresenceSample {
        human_clients: 0,
        last_input_ms: None,
        client_input_ms: Default::default(),
        client_views: Vec::new(),
        sampled_at_ms: 1_000,
    });

    let snapshot = fold_cached(snapshot, Some(&frame), &runtime);

    assert_eq!(
        snapshot.presence,
        Some(crate::store::snapshot::SidebarPresence::Detached)
    );
}

#[test]
fn enrich_workspace_rejects_sidebar_chrome_and_defers_presence() {
    let (dir, runtime, mut snapshot) = runtime();
    snapshot.now = Timestamp::from_millisecond(1_700_000_000_000).unwrap();
    let own = pane(
        "terminal_sidebar",
        crate::pane::SIDEBAR_CHROME_TITLE,
        "/repo",
    );
    let own_id = own.pane_id.clone();
    let working = pane("terminal_work", "zsh", "/repo");
    let mut frame =
        crate::sidebar::frame::assemble_frame(vec![own, working], 1_700_000_000_000, "rimz-test");
    frame.presence = Some(crate::store::snapshot::PresenceSample {
        human_clients: 1,
        last_input_ms: Some(1_699_999_999_000),
        client_input_ms: Default::default(),
        client_views: Vec::new(),
        sampled_at_ms: 1_700_000_000_000,
    });

    let workspace = enrich_workspace(
        snapshot,
        Some(&frame),
        &StatePaths::under(runtime.workspace_id.clone(), dir.path()).unwrap(),
        &runtime,
        None,
        cached_opts(),
        &crate::diag::DiagSink::disabled(),
    );

    assert!(
        workspace
            .snapshot()
            .rows()
            .all(|row| row.pane.as_ref().is_none_or(|pane| pane.pane_id != own_id)),
        "sidebar chrome is rejected before shared pairing and admission"
    );
    assert!(
        workspace
            .snapshot()
            .agent_panes
            .iter()
            .all(|agent| agent.pane_id != own_id)
    );
    assert_eq!(
        workspace.snapshot().presence,
        None,
        "presence stays unclassified until project_local runs"
    );
}

/// Every row asserts the same idle verdict; each pins a separate fix, so the
/// inputs and the assertion are carried over verbatim.
#[test]
fn presence_reads_idle_from_the_snapshot_clock_on_local_and_remote_rooms() {
    let cases = [
        // 0763535a fix(sidebar): keep remote rooms present while attached
        ("local room", false, 10_000),
        // 7af97227 fix(sidebar): honor remote tmux idle window
        ("remote room with live link stats", true, 10_000),
        // 1d523b22 fix(sidebar): keep AFK presence live
        ("idle duration tracks snapshot now", false, 30_000),
    ];

    for (label, remote, sampled_ago_ms) in cases {
        let (_dir, runtime, snapshot) = runtime();
        let snapshot = SidebarSnapshot::build(
            snapshot.workspace_id.clone(),
            Vec::new(),
            Timestamp::from_second(1_750_000_000).unwrap(),
        );
        if remote {
            let file = LinkStatsFile::new(unix_now_ms(), "client".to_owned(), stats(Some(42), 0));
            atomic::write_temp_then_rename_cache(&crate::remote::link::stats_path(&runtime), &file)
                .unwrap();
        }
        let now_ms = snapshot_now_ms(&snapshot);
        let mut frame = crate::sidebar::frame::assemble_frame(Vec::new(), 1_000, "rimz-test");
        frame.presence = Some(crate::store::snapshot::PresenceSample {
            human_clients: 1,
            last_input_ms: Some(now_ms - 999_000),
            client_input_ms: Default::default(),
            client_views: Vec::new(),
            sampled_at_ms: now_ms - sampled_ago_ms,
        });

        let snapshot = fold_producing(snapshot, Some(&frame), &runtime);

        assert_eq!(
            snapshot.presence,
            Some(crate::store::snapshot::SidebarPresence::Idle {
                last_input_ms: now_ms - 999_000
            }),
            "{label}"
        );
    }
}

fn merged_path_local_observation(now: Timestamp) -> crate::agents::LocalSessionObservation {
    crate::agents::LocalSessionObservation {
        login: None,
        kind: crate::ids::AgentKind::new_unchecked("kiro"),
        session_id: crate::ids::AgentSessionId::from("kiro-local-1"),
        workspace: PathBuf::from("/repo/main"),
        transcript_path: PathBuf::from("/kiro/kiro-local-1/messages.jsonl"),
        created_at: now - SignedDuration::from_secs(20),
        fresh_binding_at: Some(now - SignedDuration::from_secs(20)),
        first_event_at: Some(now - SignedDuration::from_secs(10)),
        last_activity: now - SignedDuration::from_secs(10),
        projection: crate::agents::LocalSessionProjection::Lifecycle(Box::new(
            crate::agents::LocalSessionState {
                status: AgentStatus::Running,
                phase: crate::agents::lifecycle::TurnPhase::Reasoning,
                latest_prompt: Some("ping".to_owned()),
                native_prompt_detail: None,
                waiting_since: None,
                usage: Some(crate::agents::AgentUsageSummary::from_percent(25)),
            },
        )),
    }
}

#[track_caller]
fn merged_path_fixture(
    root: &Path,
    now: Timestamp,
) -> (
    StatePaths,
    RuntimePaths,
    Store,
    SidebarSnapshot,
    crate::sidebar::frame::PaneFrame,
    crate::sidebar::frame::PaneFrame,
    crate::config::MachineConfig,
    Vec<crate::agents::LocalSessionObservation>,
) {
    let workspace = WorkspaceId::from_project_root(root);
    let state = StatePaths::under(workspace.clone(), &root.join("state")).unwrap();
    let runtime = RuntimePaths::under(workspace.clone(), &root.join("runtime")).unwrap();
    state.ensure_dirs().unwrap();
    runtime.ensure_dirs().unwrap();
    let store = Store::open(state.clone(), runtime.clone()).unwrap();

    let mut bg_stamped_pane = pane("terminal_bg_stamped", "claude", "/repo/main");
    bg_stamped_pane.view_id = Some("tab_bg".to_owned());
    bg_stamped_pane.view_name = Some("dashboard".to_owned());
    bg_stamped_pane.pane_process_start = Some(now - SignedDuration::from_secs(300));

    let mut bg_unstamped_pane = pane("terminal_bg_unstamped", "zsh", "/repo/main");
    bg_unstamped_pane.view_id = Some("tab_bg".to_owned());
    bg_unstamped_pane.view_name = Some("dashboard".to_owned());

    let mut sidebar_pane = pane(
        "terminal_sidebar",
        crate::pane::SIDEBAR_CHROME_TITLE,
        "/repo/main",
    );
    sidebar_pane.view_id = Some("tab_bg".to_owned());
    sidebar_pane.view_name = Some("dashboard".to_owned());

    let mut lazy_old = pane("terminal_lazy_old", "codex", "/repo/main");
    lazy_old.pane_process_start = Some(now - SignedDuration::from_secs(600));
    let mut lazy_new = pane("terminal_lazy_new", "codex", "/repo/main");
    lazy_new.pane_process_start = Some(now - SignedDuration::from_secs(12));

    let mut kiro_pane = pane("terminal_kiro", "kiro-cli chat", "/repo/main");
    kiro_pane.pane_process_start = Some(now - SignedDuration::from_secs(60));

    let mut host_pane = pane("terminal_host", "claude remote-control", "/repo/main");
    host_pane.view_id = Some("tab_bg".to_owned());
    host_pane.view_name = Some("dashboard".to_owned());
    assert!(crate::pane::pane_runs_daemon_host(&host_pane));

    let mut daemon_live_pane = pane("terminal_daemon_kept", "codex", "/repo/main");
    daemon_live_pane.pane_process_start = Some(now - SignedDuration::from_secs(120));

    let mut bg_agent = root_agent("claude", "bg-stamped-1", None);
    bg_agent.worktree_path = Some("/repo/main".to_owned());
    bg_agent.last_activity = now - SignedDuration::from_secs(5);
    bg_agent.pane = Some(bg_stamped_pane.clone());

    let mut lazy_agent = root_agent("codex", "lazy-codex-1", None);
    lazy_agent.worktree_path = Some("/repo/main".to_owned());
    lazy_agent.registered_at = Some(now - SignedDuration::from_secs(8));
    lazy_agent.last_activity = now - SignedDuration::from_secs(2);

    let mut host_agent = root_agent("claude", "host-dropped-1", None);
    host_agent.worktree_path = Some("/repo/main".to_owned());
    host_agent.last_activity = now - SignedDuration::from_secs(4);
    host_agent.pane = Some(host_pane.clone());

    let mut daemon_dropped = root_agent("codex", "daemon-dropped-1", None);
    daemon_dropped.last_activity = now - SignedDuration::from_secs(30);
    daemon_dropped.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "daemon-dropped-1",
        77,
        None,
    ));

    let mut daemon_kept = root_agent("codex", "daemon-kept-1", None);
    daemon_kept.worktree_path = Some("/repo/main".to_owned());
    daemon_kept.last_activity = now - SignedDuration::from_secs(15);
    daemon_kept.pane = Some(daemon_live_pane.clone());
    daemon_kept.runtime_owner = Some(RuntimeOwner::new(
        RuntimeOwnerKind::Agent,
        "daemon-kept-1",
        77,
        None,
    ));

    atomic::write_temp_then_rename_cache(
        &daemon_reap_path(&runtime),
        &DaemonReap {
            produced_at_ms: unix_now_ms(),
            daemon_pids: BTreeSet::from([77]),
            loaded: Some(BTreeSet::from(["other-loaded".to_owned()])),
        },
    )
    .unwrap();

    let snapshot = SidebarSnapshot::build_with_agents(
        workspace,
        vec![
            bg_agent,
            lazy_agent,
            host_agent,
            daemon_dropped,
            daemon_kept,
        ],
        now,
    );
    let frame = crate::sidebar::frame::assemble_frame(
        vec![
            bg_stamped_pane,
            bg_unstamped_pane.clone(),
            sidebar_pane.clone(),
            lazy_old,
            lazy_new,
            kiro_pane,
            host_pane.clone(),
            daemon_live_pane,
        ],
        1_750_000_000_000,
        "rimz-test",
    );
    let daemon_only_frame = crate::sidebar::frame::assemble_frame(
        vec![sidebar_pane, host_pane, bg_unstamped_pane],
        1_750_000_000_000,
        "rimz-test",
    );

    let mut config = crate::config::MachineConfig::default();
    config.sidebar.focus_key = "Alt+q".into();
    config.theme.display.provider_list = vec!["claude".into(), "codex".into()];
    config.agents.attention.stalled_after_secs = std::num::NonZeroU32::new(1800).unwrap();

    (
        state,
        runtime,
        store,
        snapshot,
        frame,
        daemon_only_frame,
        config,
        vec![merged_path_local_observation(now)],
    )
}

fn in_fixture_env<T>(root: &Path, run: impl FnOnce() -> T) -> T {
    let env = [
        ("HOME", "home"),
        ("RIMZ_HOME", "rimz"),
        ("XDG_CONFIG_HOME", "xdg/config"),
        ("XDG_STATE_HOME", "xdg/state"),
        ("XDG_DATA_HOME", "xdg/data"),
        ("XDG_CACHE_HOME", "xdg/cache"),
    ]
    .into_iter()
    .map(|(k, d)| (k.to_owned(), root.join(d).to_string_lossy().into_owned()))
    .collect();
    crate::utils::env::with_frame(env, root.to_path_buf(), run)
}

#[test]
fn merged_pane_fold_preserves_admission_pairing_local_sessions_and_reap() {
    let dir = tempfile::tempdir().unwrap();
    let now = Timestamp::from_second(1_750_000_000).unwrap();
    in_fixture_env(dir.path(), || {
        let (state, runtime, store, snapshot, frame, daemon_only_frame, config, observations) =
            merged_path_fixture(dir.path(), now);
        let run_fold = |producing, local_sessions, active_frame| {
            let mut opts = if producing {
                producing_opts()
            } else {
                cached_opts()
            };
            opts.config = Some(std::sync::Arc::new(config.clone()));
            opts.agent_projection.local_sessions = local_sessions;
            enrich(
                snapshot.clone(),
                Some(active_frame),
                &state,
                &runtime,
                producing.then_some(&store),
                None,
                opts,
                &crate::diag::DiagSink::disabled(),
            )
        };

        let producer = run_fold(true, observations.clone(), &frame);
        let consumer = run_fold(false, observations, &frame);
        let consumer_no_local = run_fold(false, Vec::new(), &frame);
        let daemon_only = run_fold(false, Vec::new(), &daemon_only_frame);

        assert_eq!(producer, consumer);
        assert!(
            producer
                .agent_panes
                .iter()
                .any(|p| p.pane_id.raw() == "terminal_bg_stamped")
        );
        assert!(producer.rows().all(|r| {
            r.pane
                .as_ref()
                .is_none_or(|p| p.pane_id.raw() != "terminal_bg_unstamped")
        }));
        assert!(producer.rows().all(|r| {
            r.pane
                .as_ref()
                .is_none_or(|p| p.pane_id.raw() != "terminal_sidebar")
        }));
        assert!(
            producer
                .agent_panes
                .iter()
                .any(|p| p.pane_id.raw() == "terminal_lazy_new"
                    && p.agent_id.as_deref() == Some("lazy-codex-1"))
        );
        assert!(
            producer
                .agent_panes
                .iter()
                .any(|p| p.pane_id.raw() == "terminal_kiro"
                    && p.agent_id.as_deref() == Some("kiro-local-1"))
        );
        assert!(
            consumer_no_local
                .agent_panes
                .iter()
                .all(|p| p.agent_id.as_deref() != Some("kiro-local-1"))
        );
        assert!(
            producer
                .agents
                .iter()
                .all(|a| a.agent_id != "host-dropped-1")
        );
        assert!(
            producer
                .agents
                .iter()
                .all(|a| a.agent_id != "daemon-dropped-1")
        );
        assert!(
            producer
                .agents
                .iter()
                .any(|a| a.agent_id == "daemon-kept-1")
        );
        assert_eq!(binding_log_lines(&state), 1);
        assert!(!producer.only_daemon_view_remains);
        assert!(daemon_only.only_daemon_view_remains);
        assert_eq!(producer.sidebar.focus_key, "Alt+q");
        assert_eq!(producer.theme.display.provider_list, ["claude", "codex"]);
        assert_eq!(producer.attention.stalled_after_secs.get(), 1800);
        assert_eq!(producer.keys, config.sidebar_keymap());
    });
}

#[test]
fn enrich_core_builds_pane_index_pane_refs_and_machine_config_once_per_group() {
    use crate::testkit::host_pass::{Counter, thread_counters};

    let dir = tempfile::tempdir().unwrap();
    let now = Timestamp::from_second(1_750_000_000).unwrap();
    in_fixture_env(dir.path(), || {
        let (state, runtime, _store, snapshot, frame, _daemon_only, config, observations) =
            merged_path_fixture(dir.path(), now);
        let counts = thread_counters();

        let run = |local_sessions| {
            let mut opts = cached_opts();
            opts.config = Some(std::sync::Arc::new(config.clone()));
            opts.agent_projection.local_sessions = local_sessions;
            counts.reset();
            let _ = enrich(
                snapshot.clone(),
                Some(&frame),
                &state,
                &runtime,
                None,
                None,
                opts,
                &crate::diag::DiagSink::disabled(),
            );
            (
                counts.get(Counter::PaneBindingIndexBuild),
                counts.get(Counter::PaneFrameToRefs),
                counts.get(Counter::ApplyMachineConfig),
            )
        };

        assert_eq!(
            run(observations),
            (3, 1, 1),
            "with observations and daemon reap: 1 local-session + 1 reap + 1 pane-fold index, 1 to_pane_refs, 1 apply_machine_config"
        );
        assert_eq!(
            run(Vec::new()),
            (2, 1, 1),
            "without observations and with daemon reap: 0 local-session + 1 reap + 1 pane-fold index, 1 to_pane_refs, 1 apply_machine_config"
        );
        std::fs::remove_file(daemon_reap_path(&runtime)).unwrap();
        assert_eq!(
            run(Vec::new()),
            (1, 1, 1),
            "without observations or daemon reap: 0 local-session + 0 reap + 1 pane-fold index, 1 to_pane_refs, 1 apply_machine_config"
        );
    });
}
