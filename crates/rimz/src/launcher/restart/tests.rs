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
        let mut second = order(None);
        room.restart().order(&mut second, &mut |_| {}).unwrap();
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
    let mut order = order(None);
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
        (
            room.restart().wait(&mut order, pane),
            provider.join().unwrap(),
        )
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
    let socket = room.wrapper();
    socket
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let (store, pane) = (&room.store, &room.pane);
    let mut order = order(None);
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
            let mut nudge = [0u8; 1];
            socket.recv(&mut nudge).unwrap();
            let entries = crate::store::hibernate::read(store.paths());
            drop_the_order();
            (nudge, entries)
        });
        (
            room.restart().wait(&mut order, pane),
            wrapper.join().unwrap(),
        )
    });
    let (nudge, entries) = stopped_again;
    assert_eq!(&nudge, b"u");
    let [entry] = &entries[..] else {
        panic!("{entries:?}");
    };
    assert_eq!(entry.stage, Stage::Stopping);
    assert_eq!(entry.restart.as_ref(), Some(&order));
    assert!(matches!(outcome, Ok(None)), "{outcome:?}");
}

#[test]
fn an_older_hold_that_fails_to_wake_is_tried_again_and_then_given_up() {
    let room = Room::new("claude");
    let _wrapper = room.wrapper();
    let (store, pane) = (&room.store, &room.pane);
    let mut order = order(None);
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
        (room.restart().wait(&mut order, pane), hold.join().unwrap())
    });
    assert!(matches!(outcome, Ok(None)), "{outcome:?}");
    assert_eq!(tries, 2);
}

fn run_drainer_probe<R>(
    store: &Store,
    before_reply: impl FnOnce() + Send,
    body: impl FnOnce() -> R,
) -> (R, Option<jiff::Timestamp>) {
    use std::io::{BufRead as _, Write as _};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, Ordering};

    std::fs::create_dir_all(store.paths().hook_ingress_log.parent().unwrap()).unwrap();
    std::fs::write(&store.paths().hook_ingress_log, b"queued-frame\n").unwrap();
    let socket = store.runtime_paths().hook_drainer_socket_path();
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let finished = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let drainer = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let mut reader = std::io::BufReader::new(stream);
                        let mut request = String::new();
                        reader.read_line(&mut request).unwrap();
                        before_reply();
                        let drained_at = jiff::Timestamp::now();
                        let mut stream = reader.into_inner();
                        stream
                            .write_all(b"{\"applied\":1,\"reply\":null}\n")
                            .unwrap();
                        stream.flush().unwrap();
                        return Some(drained_at);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        if finished.load(Ordering::Acquire) {
                            return None;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("drainer probe accept failed: {err}"),
                }
            }
            None
        });
        let result = body();
        finished.store(true, Ordering::Release);
        let drained_at = drainer.join().unwrap();
        let _ = std::fs::remove_file(&socket);
        (result, drained_at)
    })
}

#[test]
fn restart_order_drains_ingress_before_recording_and_restamps_cutoff() {
    let room = Room::new("claude");
    let _wrapper = room.wrapper();
    let mut initial = order(None);
    initial.ordered_at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60);
    let captured_mid_restart = initial.ordered_at + jiff::SignedDuration::from_secs(10);

    let (result, drained_at) = run_drainer_probe(
        &room.store,
        || {
            assert!(
                crate::store::hibernate::read(room.store.paths()).is_empty(),
                "drain_ingress must run before order_restart records the hibernation entry"
            );
        },
        || room.restart().order(&mut initial, &mut |_| {}),
    );
    result.unwrap();
    let drained_at = drained_at.expect("Restart::order must drain pending hook ingress");
    let [entry] = &crate::store::hibernate::read(room.store.paths())[..] else {
        panic!("expected one recorded Stopping entry");
    };
    let recorded_order = entry.restart.as_ref().expect("recorded restart order");
    assert!(
        recorded_order.ordered_at >= drained_at,
        "restart order cutoff must be restamped after drain: ordered_at={}, drained_at={}",
        recorded_order.ordered_at,
        drained_at
    );
    assert_eq!(recorded_order.ordered_at, entry.since);
    assert_eq!(initial.ordered_at, entry.since);

    let mut stop_obs = crate::agents::AgentLifecycleObservation::new(
        Some(room.agent.agent_id.clone()),
        crate::agents::LifecycleSignal::TurnEnded {
            errored: false,
            parked_on_background: false,
            turn_id: None,
        },
    );
    stop_obs.pane_id = Some(room.pane.clone());
    let receipt = room
        .store
        .for_hook_ingress(crate::ids::EventId::new(), captured_mid_restart)
        .append_agent_lifecycle(crate::store::writer::AgentLifecycleIntent {
            session_name: &room.workspace.session_name,
            agent_kind: room.agent.kind.clone(),
            event_name: "Stop",
            observation: &stop_obs,
            spawned_subagents: &[],
        })
        .unwrap();
    assert!(
        !receipt.fenced && !receipt.events.is_empty(),
        "hook captured before order_restart recorded the entry must not be fenced"
    );
}

#[test]
fn restart_wait_give_again_drains_ingress_and_restamps_order() {
    let room = Room::new("claude");
    let _wrapper = room.wrapper();
    let (store, pane) = (&room.store, &room.pane);
    crate::store::hibernate::record(store.paths(), room.entry(Stage::Hibernating, None)).unwrap();
    let mut initial = order(None);
    initial.ordered_at = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60);

    let ((outcome, carried), drained_at) = run_drainer_probe(
        store,
        || {
            let entries = crate::store::hibernate::read(store.paths());
            assert!(
                entries.iter().all(|entry| entry.restart.is_none()),
                "give_again must drain ingress before recording the restart order"
            );
        },
        || {
            std::thread::scope(|scope| {
                let provider = scope.spawn(|| {
                    let deadline = Instant::now() + Duration::from_secs(10);
                    while Instant::now() < deadline {
                        if let Some(pending) = read_wake_pending(store.runtime_paths(), pane) {
                            crate::harness::hibernate::clear_wake_pending(
                                store.runtime_paths(),
                                pane,
                            );
                            return pending.restart;
                        }
                        std::thread::sleep(AWAIT_POLL);
                    }
                    None
                });
                (
                    room.restart().wait(&mut initial, pane),
                    provider.join().unwrap(),
                )
            })
        },
    );
    assert!(
        matches!(outcome, Ok(Some(RestartOutcome::Started))),
        "{outcome:?}"
    );
    let drained_at = drained_at.expect("Restart::wait give_again must drain pending hook ingress");
    let carried = carried.expect("wake must carry the re-given restart order");
    assert!(
        carried.ordered_at >= drained_at,
        "give_again must restamp ordered_at after drain: ordered_at={}, drained_at={}",
        carried.ordered_at,
        drained_at
    );
}
