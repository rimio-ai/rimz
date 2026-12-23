use super::*;
use crate::harness::hibernate::read_wake_pending;

#[test]
fn restarting_peer_fails_only_its_open_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace_id = crate::WorkspaceId::from_project_root(dir.path());
    let store = crate::Store::open(
        crate::StatePaths::under(workspace_id.clone(), &dir.path().join("state")).unwrap(),
        crate::RuntimePaths::under(workspace_id, &dir.path().join("runtime")).unwrap(),
    )
    .unwrap();
    let mut peer = crate::testkit::agent_state("claude", "peer", jiff::Timestamp::now());
    peer.launch_id = Some("peer-launch".into());
    peer.launched_by = Some(crate::agents::LaunchedBy {
        kind: peer.kind.clone(),
        agent_id: "launcher".into(),
    });
    let adapter = crate::agents::find_definition("claude").unwrap();
    let record = crate::harness::run::create_peer_prompt(
        store.paths(),
        &peer,
        None,
        adapter,
        "task",
        dir.path(),
        crate::store::run::ReportTo::Launcher,
    )
    .unwrap()
    .unwrap();
    crate::harness::run::record_lifecycle(
        store.paths(),
        &record.run_id,
        "claude",
        &crate::agents::AgentLifecycleObservation::new(
            Some(peer.agent_id.clone()),
            crate::agents::LifecycleSignal::TurnStarted { turn_id: None },
        ),
        None,
        || None,
    )
    .unwrap();
    let mut team = crate::store::run::RunRecord::new(
        store.paths().workspace_id.clone(),
        peer.kind.clone(),
        crate::agents::PermissionMode::Auto,
        "ship the feature".to_owned(),
        dir.path().to_path_buf(),
    );
    team.team = Some(crate::store::run::TeamRun {
        launch_id: "peer-launch".into(),
        instance: "forge#x".parse().unwrap(),
    });
    crate::harness::run::create(store.paths(), &team).unwrap();
    settle_peer(&store, &peer, &mut |warning| panic!("{warning}"));
    let failed = crate::harness::run::load(store.paths(), &record.run_id).unwrap();
    assert_eq!(failed.status, crate::store::run::RunStatus::Failed);
    assert_eq!(failed.failure_tail.as_deref(), Some("peer restarted"));
    assert!(
        failed.report_message_id.is_none(),
        "failed turn remains eligible for the fleet reporter"
    );
    settle_peer(&store, &peer, &mut |warning| panic!("{warning}"));
    let mut runs = crate::harness::run::list(store.paths()).unwrap();
    runs.sort_by_key(|run| run.team.is_some());
    assert_eq!(runs, vec![failed, team]);
}

#[test]
fn an_older_wrapper_that_drops_the_order_is_given_it_again_and_woken() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let workspace = crate::WorkspaceResolver::resolve_under(dir.path(), None, dir.path()).unwrap();
    let store = crate::Store::open(
        crate::StatePaths::under(workspace.workspace_id.clone(), &dir.path().join("state"))
            .unwrap(),
        crate::RuntimePaths::under(workspace.workspace_id.clone(), &dir.path().join("runtime"))
            .unwrap(),
    )
    .unwrap();
    let agent = crate::testkit::agent_state("claude", "session", jiff::Timestamp::now());
    let pane: PaneId = "tmux:%3".parse().unwrap();
    let socket = store.runtime_paths().wrapper_control_socket_path(&pane);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let _wrapper = std::os::unix::net::UnixDatagram::bind(&socket).unwrap();
    crate::store::hibernate::record(
        store.paths(),
        Entry {
            kind: agent.kind.clone(),
            agent_id: agent.agent_id.clone(),
            pane_id: pane.clone(),
            since: jiff::Timestamp::now(),
            wake_error: None,
            wake_retry: None,
            restart: None,
            reclaimed_bytes: 0,
            stage: Stage::Hibernating,
            wrapper_pid: Some(std::process::id()),
            wrapper_start: crate::proc::process_start_token(std::process::id()),
        },
    )
    .unwrap();
    let (posture, _) = swap::restart_posture(
        &agent,
        &[],
        dir.path(),
        &crate::config::MachineConfig::default(),
    )
    .unwrap();
    let request =
        swap::fresh_launch_request(&agent, swap::restart_cell(&agent, &posture), None).unwrap();
    let order = RestartOrder {
        ordered_at: jiff::Timestamp::now(),
        tried: false,
        account: None,
        continue_session: true,
        no_continue: false,
        run: None,
        abandons_run: None,
        unbriefed: false,
    };
    let restart = Restart {
        workspace: &workspace,
        store: &store,
        agent: &agent,
        agents: &[],
        pane: &pane,
        cwd: dir.path(),
        posture: &posture,
        request: &request,
        focus: LaunchFocus::Keep,
    };
    let (outcome, carried) = std::thread::scope(|scope| {
        let provider = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if let Some(pending) = read_wake_pending(store.runtime_paths(), &pane) {
                    crate::harness::hibernate::clear_wake_pending(store.runtime_paths(), &pane);
                    return pending.restart;
                }
                std::thread::sleep(AWAIT_POLL);
            }
            None
        });
        (restart.wait(&order, &pane, 0), provider.join().unwrap())
    });
    assert!(
        matches!(outcome, Ok(RestartOutcome::Started)),
        "{outcome:?}"
    );
    assert_eq!(carried, Some(order));
}
