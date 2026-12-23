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

struct Room {
    dir: tempfile::TempDir,
    workspace: ResolvedWorkspace,
    store: Store,
    agent: AgentState,
    pane: PaneId,
    posture: ResumePosture,
    request: AgentLaunchRequest,
}

impl Room {
    fn new(kind: &str) -> Self {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let workspace =
            crate::WorkspaceResolver::resolve_under(dir.path(), None, dir.path()).unwrap();
        let id = &workspace.workspace_id;
        let store = crate::Store::open(
            crate::StatePaths::under(id.clone(), &dir.path().join("state")).unwrap(),
            crate::RuntimePaths::under(id.clone(), &dir.path().join("runtime")).unwrap(),
        )
        .unwrap();
        let agent = crate::testkit::agent_state(kind, "session", jiff::Timestamp::now());
        let (posture, _) = swap::restart_posture(
            &agent,
            &[],
            dir.path(),
            &crate::config::MachineConfig::default(),
        )
        .unwrap();
        let request =
            swap::fresh_launch_request(&agent, swap::restart_cell(&agent, &posture), None).unwrap();
        Self {
            dir,
            workspace,
            store,
            agent,
            pane: "tmux:%3".parse().unwrap(),
            posture,
            request,
        }
    }

    fn restart(&self) -> Restart<'_> {
        Restart {
            workspace: &self.workspace,
            store: &self.store,
            agent: &self.agent,
            agents: &[],
            pane: &self.pane,
            cwd: self.dir.path(),
            posture: &self.posture,
            request: &self.request,
            focus: LaunchFocus::Keep,
        }
    }

    fn wrapper(&self) -> std::os::unix::net::UnixDatagram {
        let socket = self
            .store
            .runtime_paths()
            .wrapper_control_socket_path(&self.pane);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        std::os::unix::net::UnixDatagram::bind(&socket).unwrap()
    }

    fn entry(&self, stage: Stage, restart: Option<RestartOrder>) -> Entry {
        Entry {
            kind: self.agent.kind.clone(),
            agent_id: self.agent.agent_id.clone(),
            pane_id: self.pane.clone(),
            since: jiff::Timestamp::now(),
            wake_error: None,
            wake_retry: None,
            restart,
            reclaimed_bytes: 0,
            stage,
            wrapper_pid: Some(std::process::id()),
            wrapper_start: crate::proc::process_start_token(std::process::id()),
        }
    }

    fn handed_over_run(&self) -> crate::ids::RunId {
        let run = crate::store::run::RunRecord::new(
            self.store.paths().workspace_id.clone(),
            self.agent.kind.clone(),
            crate::agents::PermissionMode::Auto,
            "task".to_owned(),
            self.dir.path().to_path_buf(),
        );
        crate::harness::run::create(self.store.paths(), &run).unwrap();
        crate::harness::run::hand_over(self.store.paths(), &run.run_id, Some(self.pane.clone()))
            .unwrap();
        run.run_id
    }

    fn wake(&self, restart: Option<RestartOrder>, started: Option<Duration>) {
        let runtime = self.store.runtime_paths();
        let (kind, agent_id) = (&self.agent.kind, &self.agent.agent_id);
        let pid = std::process::id();
        crate::harness::hibernate::record_wake_pending(
            runtime,
            &self.pane,
            kind,
            agent_id,
            Some(pid),
            crate::proc::process_start_token(pid),
            false,
            restart,
        );
        if let Some(ago) = started {
            crate::harness::hibernate::stamp_wake_resumed(
                runtime,
                &self.pane,
                kind,
                agent_id,
                None,
                jiff::Timestamp::now() - ago,
            );
        }
    }

    fn assert_refuses_a_second(&self, run: &crate::ids::RunId, first: &str) {
        let paths = self.store.paths();
        let standing = || {
            (
                crate::store::hibernate::read(paths),
                read_wake_pending(self.store.runtime_paths(), &self.pane),
                crate::harness::run::load(paths, run)
                    .unwrap()
                    .handed_over_from,
            )
        };
        let before = standing();
        let refused = self
            .restart()
            .carry_out(&order(Some(run)), &mut |_| {})
            .unwrap_err();
        assert!(
            matches!(
                refused.downcast_ref(),
                Some(crate::harness::hibernate::HibernateErr::RestartPending)
            ),
            "{first}: {refused:#}"
        );
        assert_eq!(standing(), before, "{first}");
        assert_eq!(before.2.as_ref(), Some(&self.pane), "{first}");
    }
}

fn order(run: Option<&crate::ids::RunId>) -> RestartOrder {
    RestartOrder {
        ordered_at: jiff::Timestamp::now(),
        tried: false,
        account: None,
        continue_session: true,
        no_continue: false,
        run: run.cloned(),
        abandons_run: None,
        unbriefed: false,
    }
}

#[test]
fn a_second_restart_leaves_a_first_that_is_stopping_alone() {
    let room = Room::new("claude");
    let _wrapper = room.wrapper();
    let run = room.handed_over_run();
    crate::store::hibernate::record(
        room.store.paths(),
        room.entry(Stage::Stopping, Some(order(Some(&run)))),
    )
    .unwrap();
    room.assert_refuses_a_second(&run, "stopping");
}

#[test]
fn a_second_restart_leaves_a_first_that_is_waking_or_starting_alone() {
    let room = Room::new("claude");
    let run = room.handed_over_run();
    for started in [None, Some(Duration::ZERO)] {
        room.wake(Some(order(Some(&run))), started);
        let wrapper = room.wrapper();
        room.assert_refuses_a_second(&run, "live socket");
        drop(wrapper);
        std::fs::remove_file(
            room.store
                .runtime_paths()
                .wrapper_control_socket_path(&room.pane),
        )
        .unwrap();
        room.assert_refuses_a_second(&run, "no socket");
    }
}

#[test]
fn a_restart_goes_ahead_over_a_plain_wake_and_a_first_restart_that_ran_unreported() {
    for (kind, first, started) in [
        ("claude", None, None),
        ("claude", None, Some(Duration::ZERO)),
        ("codex", Some(order(None)), Some(Duration::from_secs(11))),
    ] {
        let room = Room::new(kind);
        let _wrapper = room.wrapper();
        room.wake(first, started);
        let second = order(None);
        room.restart().order(&second, &mut |_| {}).unwrap();
        let entries = crate::store::hibernate::read(room.store.paths());
        assert_eq!(
            entries.first().and_then(|entry| entry.restart.as_ref()),
            Some(&second),
            "{kind}"
        );
    }
}

#[test]
fn an_older_wrapper_that_drops_the_order_is_given_it_again_and_woken() {
    let room = Room::new("claude");
    let _wrapper = room.wrapper();
    let (store, pane) = (&room.store, &room.pane);
    crate::store::hibernate::record(store.paths(), room.entry(Stage::Hibernating, None)).unwrap();
    let order = order(None);
    let (outcome, carried) = std::thread::scope(|scope| {
        let provider = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if let Some(pending) = read_wake_pending(store.runtime_paths(), pane) {
                    crate::harness::hibernate::clear_wake_pending(store.runtime_paths(), pane);
                    return pending.restart;
                }
                std::thread::sleep(AWAIT_POLL);
            }
            None
        });
        (room.restart().wait(&order, pane), provider.join().unwrap())
    });
    assert!(
        matches!(outcome, Ok(Some(RestartOutcome::Started))),
        "{outcome:?}"
    );
    assert_eq!(carried, Some(order));
}

#[test]
fn an_order_a_wake_dropped_is_given_once_more_and_then_given_up() {
    let room = Room::new("claude");
    let _wrapper = room.wrapper();
    let (store, pane) = (&room.store, &room.pane);
    let order = order(None);
    let rest = |restart| {
        crate::store::hibernate::record(store.paths(), room.entry(Stage::Hibernating, restart))
            .unwrap();
    };
    let drop_the_order = || {
        room.wake(None, Some(Duration::ZERO));
        crate::store::hibernate::withdraw(store.paths(), &room.agent.kind, &room.agent.agent_id)
            .unwrap();
    };
    rest(Some(order.clone()));
    let (outcome, stopped_again) = std::thread::scope(|scope| {
        let wrapper = scope.spawn(|| {
            drop_the_order();
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if let [entry] = &crate::store::hibernate::read(store.paths())[..]
                    && entry.restart.as_ref() == Some(&order)
                {
                    let stage = entry.stage();
                    drop_the_order();
                    return Some(stage);
                }
                std::thread::sleep(AWAIT_POLL);
            }
            None
        });
        (room.restart().wait(&order, pane), wrapper.join().unwrap())
    });
    assert_eq!(stopped_again, Some(Stage::Stopping));
    assert!(matches!(outcome, Ok(None)), "{outcome:?}");
}

#[test]
fn an_older_hold_that_fails_to_wake_is_tried_again_and_then_given_up() {
    let room = Room::new("claude");
    let _wrapper = room.wrapper();
    let (store, pane) = (&room.store, &room.pane);
    let order = order(None);
    let rest = |restart| {
        crate::store::hibernate::record(store.paths(), room.entry(Stage::Hibernating, restart))
            .unwrap();
    };
    rest(Some(order.clone()));
    let (outcome, tries) = std::thread::scope(|scope| {
        let hold = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut tries = 0;
            while tries < 2 && Instant::now() < deadline {
                if crate::store::hibernate::read(store.paths()).is_empty() {
                    crate::harness::hibernate::clear_wake_pending(store.runtime_paths(), pane);
                    std::thread::sleep(AWAIT_POLL * 4);
                    rest(None);
                    tries += 1;
                }
                std::thread::sleep(AWAIT_POLL);
            }
            tries
        });
        (room.restart().wait(&order, pane), hold.join().unwrap())
    });
    assert!(matches!(outcome, Ok(None)), "{outcome:?}");
    assert_eq!(tries, 2);
}
