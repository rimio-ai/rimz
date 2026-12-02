use super::*;

#[test]
fn a_managed_account_refusal_names_the_wait_flags_not_a_task_run() {
    let message = window_refusal(WindowRefusal::ManagedAccount {
        kind: "qwen".into(),
    })
    .to_string();
    assert_eq!(
        message,
        "qwen chooses its account per launch, so the room has no qwen account whose windows \
         a wait can read; window.* terms do not support qwen"
    );
    for wrong in ["before the run", "window triggers", "task"] {
        assert!(!message.contains(wrong), "{message}");
    }
}

/// A join's poll reads the history again only once the log's length or modification time
/// moved since a read that found no outcome.
#[test]
fn a_join_rereads_the_history_only_once_the_log_changes() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::wait::tests::a_join_rereads_the_history_only_once_the_log_changes",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let target = TaskTarget {
        kind: AgentKind::new_unchecked("claude"),
        session: "session".into(),
        handle: "@coder".to_owned(),
    };
    let mut canceled = super::super::run_log::LoopRunRecord::new(
        "shell-b",
        super::super::run_log::LoopRunResult::Canceled,
        super::super::run_log::LoopRunMode::Manual,
        0,
    );
    canceled.wakes = Some(target.clone());
    let mut join = ShellJoin {
        paths: StatePaths::for_project_root(root.path()).unwrap(),
        root: root.path().to_owned(),
        name: "shell-a".to_owned(),
        armed_at: canceled.at,
        target,
        unchanged: None,
    };
    super::super::run_log::record_stopped(root.path(), &canceled, Some(TaskKind::WakeUp));
    assert!(join.ended().is_none(), "another shell's outcome");
    // The same bytes but for the name, so the log keeps its length and modification time.
    let log = crate::disk::paths::logs_dir().join("loop-runs.log.jsonl");
    let modified = std::fs::metadata(&log).unwrap().modified().unwrap();
    let text = std::fs::read_to_string(&log).unwrap();
    std::fs::write(&log, text.replace("shell-b", "shell-a")).unwrap();
    let touch = |at| {
        std::fs::File::options()
            .write(true)
            .open(&log)
            .unwrap()
            .set_modified(at)
            .unwrap();
    };
    touch(modified);
    assert!(join.ended().is_none(), "an unchanged log is read again");
    touch(modified + Duration::from_secs(1));
    assert_eq!(
        join.ended().map(|record| record.task),
        Some("shell-a".to_owned())
    );
}

#[test]
fn wake_row_reports_watching_when_shell_verdict_is_recorded() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::wait::tests::wake_row_reports_watching_when_shell_verdict_is_recorded",
    ) {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let paths = StatePaths::for_project_root(root.path()).unwrap();
    let runtime = RuntimePaths::for_state(&paths).unwrap();
    let room = RoomSource {
        runtime: Some(runtime),
        room_open: false,
        source: None,
    };
    let armed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let entry = TaskEntry {
        root: root.path().to_path_buf(),
        watch: Some(WatchSpec::Command("exit 3".to_owned())),
        wait: Some(TaskTarget {
            kind: AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@coder".to_owned(),
        }),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    let within_grace = armed_at + jiff::SignedDuration::from_secs(5);
    let past_grace = armed_at + jiff::SignedDuration::from_secs(60);
    let state_at = |now| {
        WakeRow::new(
            "shell-wake-state",
            &entry,
            ArmState::Live,
            None,
            None,
            &[],
            &room,
            now,
        )
        .state
    };

    assert!(state_at(within_grace) == WakeState::Starting);
    assert!(state_at(past_grace) == WakeState::Lost);

    let output = super::super::signal::wait_output_path(&paths, "shell-wake-state", &entry);
    for verdict in [
        crate::harness::signal::WatchVerdict::Exited {
            code: Some(3),
            elapsed_ms: 400,
        },
        crate::harness::signal::WatchVerdict::TimedOut { elapsed_ms: 2_000 },
    ] {
        super::super::signal::publish_wait_verdict(&output, armed_at, &verdict).unwrap();
        assert!(state_at(past_grace) == WakeState::Watching);
        assert!(state_at(within_grace) == WakeState::Watching);
    }

    // A sidecar from an earlier arming is ignored by WatchLiveness.
    super::super::signal::publish_wait_verdict(
        &output,
        armed_at - jiff::SignedDuration::from_secs(5),
        &crate::harness::signal::WatchVerdict::Exited {
            code: Some(0),
            elapsed_ms: 100,
        },
    )
    .unwrap();
    assert!(state_at(within_grace) == WakeState::Starting);
    assert!(state_at(past_grace) == WakeState::Lost);

    super::super::signal::publish_wait_verdict(
        &output,
        armed_at,
        &crate::harness::signal::WatchVerdict::Running { elapsed_ms: 100 },
    )
    .unwrap();
    assert!(state_at(past_grace) == WakeState::Lost);
    std::fs::write(super::super::signal::wait_verdict_path(&output), b"bad").unwrap();
    assert!(state_at(past_grace) == WakeState::Lost);
}

#[test]
fn wake_row_counts_down_to_next_repeating_status_boundary() {
    let root = tempfile::tempdir().unwrap();
    let armed_at = Timestamp::from_second(1_700_000_000).unwrap();
    let entry = TaskEntry {
        root: root.path().to_path_buf(),
        watch: Some(WatchSpec::Command("sleep 600".to_owned())),
        timeout: Some("20m".to_owned()),
        wait: Some(TaskTarget {
            kind: AgentKind::new_unchecked("claude"),
            session: "session".into(),
            handle: "@coder".to_owned(),
        }),
        wait_meta: Some(crate::config::WaitMeta {
            armed_at,
            delay: None,
            reader: Some("coder".to_owned()),
            joined_until: None,
        }),
        ..TaskEntry::default()
    };
    let room = RoomSource {
        runtime: None,
        room_open: false,
        source: None,
    };
    let tz = jiff::tz::TimeZone::UTC;
    for (elapsed_secs, expected) in [
        (0, "watching 0s · status in 20m"),
        (19 * 60 + 30, "watching 19m · status in 30s"),
        (20 * 60, "watching 20m · status in 20m"),
        (47 * 60, "watching 47m · status in 13m"),
        (60 * 60, "watching 1h · status in 20m"),
    ] {
        let now = armed_at + jiff::SignedDuration::from_secs(elapsed_secs);
        let row = WakeRow::new(
            "shell-status-row",
            &entry,
            ArmState::Live,
            Some(std::process::id()),
            None,
            &[],
            &room,
            now,
        );
        assert_eq!(
            row.wait_state(&now.to_zoned_datetime(tz.clone())),
            expected,
            "elapsed={elapsed_secs}s"
        );
    }
}

/// A starting agent (a fresh provisional launch, bound or not, or a bound swap reservation)
/// arms under its launch key; an ended session and a failed provisional launch are refused.
#[test]
fn arming_agent_admits_provisional_and_swap_callers_and_refuses_unavailable_ones() {
    let dir = tempfile::tempdir().unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let caller_for = |launch_id: &str| CallerIdentity {
        kind: kind.clone(),
        launch_id: Some(launch_id.into()),
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    };
    let caller = caller_for("launch_a");
    let arm_at = || {
        let paths = StatePaths::for_project_root(dir.path()).unwrap();
        let runtime = RuntimePaths::for_state(&paths).unwrap();
        let store = Store::open_existing(paths, runtime).expect("store");
        let snapshot = store.snapshot().unwrap();
        arming_agent(&snapshot, Some(&caller), WaitKind::Shell)
            .map(|agent| (agent.agent_id.to_string(), agent.launch_key().to_string()))
            .map_err(|error| error.to_string())
    };

    let mut seen = Vec::new();
    let (_, store) = super::super::tests::swapped_store_with(dir.path(), |stage| {
        seen.push((stage.to_owned(), arm_at()));
    });
    seen.push(("registered s2".to_owned(), arm_at()));

    let expected = [
        ("starting", Ok(("launch_a", "launch_a"))),
        ("fresh", Ok(("launch_a", "launch_a"))),
        ("registered", Ok(("s1", "launch_a"))),
        ("bound", Ok(("launch_b", "launch_a"))),
        ("registered s2", Ok(("s2", "launch_a"))),
    ]
    .map(|(stage, result)| {
        (
            stage.to_owned(),
            result.map(|(agent_id, launch)| (agent_id.to_owned(), launch.to_owned())),
        )
    });
    assert_eq!(seen, expected);

    let mut snapshot = store.snapshot().unwrap();
    std::sync::Arc::make_mut(&mut snapshot.agents)
        .iter_mut()
        .find(|agent| agent.agent_id == "s2")
        .unwrap()
        .status = crate::agents::AgentStatus::Failed;
    assert_eq!(
        arming_agent(&snapshot, Some(&caller), WaitKind::Shell)
            .map(|agent| (agent.agent_id.to_string(), agent.launch_key().to_string()))
            .map_err(|error| error.to_string()),
        Ok(("s2".to_owned(), "launch_a".to_owned())),
        "a live registered session with an errored turn still arms"
    );

    let mut ended_snapshot = snapshot.clone();
    let ended_agents = std::sync::Arc::make_mut(&mut ended_snapshot.agents);
    ended_agents
        .iter_mut()
        .find(|agent| agent.agent_id == "s2")
        .unwrap()
        .ended_at = Some(Timestamp::now());
    ended_agents.push(crate::agents::AgentState::stub(
        "claude",
        "launch_dead",
        crate::agents::AgentStatus::Failed,
    ));
    let dead_caller = caller_for("launch_dead");
    let unavailable = [
        (
            "ended registered",
            arming_agent(&ended_snapshot, Some(&caller), WaitKind::Shell)
                .map(|agent| agent.agent_id.to_string())
                .map_err(|error| error.to_string()),
        ),
        (
            "failed provisional",
            arming_agent(&ended_snapshot, Some(&dead_caller), WaitKind::Shell)
                .map(|agent| agent.agent_id.to_string())
                .map_err(|error| error.to_string()),
        ),
    ];
    assert_eq!(
        unavailable,
        [
            (
                "ended registered",
                Err(
                    "RimZ identified the calling agent but its live session is unavailable"
                        .to_owned()
                )
            ),
            (
                "failed provisional",
                Err(
                    "RimZ identified the calling agent but its live session is unavailable"
                        .to_owned()
                )
            ),
        ]
    );
}

/// When the first hook adopts a provisional caller (or a bound swap reservation) between
/// resolving the caller snapshot and listing its waits, `pending_rows` and `list` still find
/// the waits armed for that launch and exclude another agent's waits.
#[test]
fn pending_rows_and_list_find_waits_after_provisional_caller_is_adopted() {
    if super::super::test_homes::reexec_with_private_homes(
        "harness::schedule::wait::tests::pending_rows_and_list_find_waits_after_provisional_caller_is_adopted",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let workspace = crate::workspace::WorkspaceResolver::resolve(dir.path(), None).unwrap();
    let kind = AgentKind::new_unchecked("claude");
    let caller = CallerIdentity {
        kind: kind.clone(),
        launch_id: Some("launch_a".into()),
        pane_id: None,
        name: None,
        profile: None,
        role: None,
    };
    let open_store = || {
        let paths = StatePaths::for_project_root(dir.path()).unwrap();
        let runtime = RuntimePaths::for_state(&paths).unwrap();
        Store::open_existing(paths, runtime).expect("store")
    };
    let arm_watch = |store: &Store, snapshot: &SidebarSnapshot, agent: &AgentState, when: &str| {
        let room = WaitRoom {
            workspace: &workspace,
            store,
            snapshot,
            sidebar_fresh: |_| false,
        };
        arm(
            &room,
            agent,
            WaitRequest {
                label: None,
                trigger: WaitTrigger::Watch {
                    when: when.to_owned(),
                },
                check_in: None,
                timeout: None,
            },
        )
        .expect("arm watch")
        .name
    };
    let names = |rows: Vec<WakeRow>| rows.into_iter().map(|row| row.name).collect::<Vec<_>>();

    let mut armed_name = None;
    let mut other_name = None;
    let mut other_agent = None;
    let mut stale_starting: Option<(SidebarSnapshot, AgentState)> = None;
    let mut stale_bound: Option<(SidebarSnapshot, AgentState)> = None;
    let mut after_first_hook = None;

    let (_, store) = super::super::tests::swapped_store_with(dir.path(), |stage| match stage {
        "starting" => {
            let store = open_store();
            let snapshot = store.snapshot().unwrap();
            let agent = arming_agent(&snapshot, Some(&caller), WaitKind::Watch)
                .expect("starting provisional caller arms")
                .clone();
            assert_eq!(agent.agent_id, "launch_a");
            armed_name = Some(arm_watch(&store, &snapshot, &agent, "pr=merged"));
            stale_starting = Some((snapshot, agent));
        }
        "fresh" => {
            let store = open_store();
            let batch = store
                .begin_agent_launch_batch(
                    &[crate::store::writer::AgentLaunchRequest {
                        login: crate::store::writer::LaunchLogin::RoomDefault,
                        kind: kind.clone(),
                        agent_id: "launch_other".into(),
                        name: crate::store::writer::AgentLaunchName::Explicit("other".into()),
                        launch: Default::default(),
                        run_id: None,
                        prompt: None,
                    }],
                    crate::store::writer::AgentLaunchScope {
                        session_name: "session".into(),
                        cwd: dir.path().into(),
                        branch: None,
                        description: None,
                    },
                )
                .expect("seed unrelated agent");
            store
                .bind_agent_launch(
                    batch.single_identity().unwrap(),
                    "session",
                    dir.path(),
                    &crate::ids::PaneId::parse("tmux:%9").unwrap(),
                    None,
                )
                .expect("bind unrelated agent");
            let snapshot = store.snapshot().unwrap();
            let other = snapshot
                .agents
                .iter()
                .find(|row| row.agent_id == "launch_other")
                .expect("unrelated agent row")
                .clone();
            other_name = Some(arm_watch(&store, &snapshot, &other, "ci=passed"));
            other_agent = Some(other);
        }
        "registered" => {
            let store = open_store();
            let (stale_snapshot, stale_agent) = stale_starting.as_ref().unwrap();
            let room = WaitRoom {
                workspace: &workspace,
                store: &store,
                snapshot: stale_snapshot,
                sidebar_fresh: |_| false,
            };
            after_first_hook = Some((
                names(pending_rows(&room, Some(stale_agent), WaitKind::Watch).unwrap()),
                names(list(&room, Some(stale_agent), WaitKind::Watch).unwrap()),
            ));
        }
        "bound" => {
            let store = open_store();
            let snapshot = store.snapshot().unwrap();
            let agent = arming_agent(&snapshot, Some(&caller), WaitKind::Watch)
                .expect("bound swap reservation arms")
                .clone();
            assert_eq!(agent.agent_id, "launch_b");
            stale_bound = Some((snapshot, agent));
        }
        _ => {}
    });

    let armed_name = armed_name.unwrap();
    let other_name = other_name.unwrap();
    let other_agent = other_agent.unwrap();
    let (stale_bound_snapshot, stale_bound_agent) = stale_bound.unwrap();
    let post_swap_room = WaitRoom {
        workspace: &workspace,
        store: &store,
        snapshot: &stale_bound_snapshot,
        sidebar_fresh: |_| false,
    };
    let (first_pending, first_listed) = after_first_hook.unwrap();
    assert_eq!(
        [
            ("after first hook: pending_rows", first_pending),
            ("after first hook: list", first_listed),
            (
                "after swap adoption: pending_rows",
                names(
                    pending_rows(&post_swap_room, Some(&stale_bound_agent), WaitKind::Watch)
                        .unwrap(),
                ),
            ),
            (
                "after swap adoption: list",
                names(list(&post_swap_room, Some(&stale_bound_agent), WaitKind::Watch).unwrap(),),
            ),
            (
                "unrelated agent: pending_rows",
                names(pending_rows(&post_swap_room, Some(&other_agent), WaitKind::Watch).unwrap()),
            ),
        ],
        [
            ("after first hook: pending_rows", vec![armed_name.clone()]),
            ("after first hook: list", vec![armed_name.clone()]),
            (
                "after swap adoption: pending_rows",
                vec![armed_name.clone()]
            ),
            ("after swap adoption: list", vec![armed_name]),
            ("unrelated agent: pending_rows", vec![other_name]),
        ]
    );
}
